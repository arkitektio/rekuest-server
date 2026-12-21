//! The sweeps: every deadline the server enforces, acted on from any backend
//! (`facade/persist/reconcile.py`).
//!
//! None of these is a timer. Each starts at a database column (`Agent.last_seen`,
//! `Task.dispatched_at`, `Task.interrupt_at`, `Task.not_before`), so a backend can be killed
//! mid-window without losing a pending decision, and any number of backends may sweep at once.
//! [`crate::reaper`] is what drives them.
//!
//! Every transition goes through the row-locked claim in [`transitions`], and candidate scans
//! lock with `SKIP LOCKED`, so a backend steps over a row another one is already handling
//! rather than queueing behind it. Cutoffs are taken from the application clock, the clock
//! `last_seen` and `dispatched_at` are written with (see [`crate::clock`]).

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::types::Json;

use crate::caller_context::CallerContext;
use crate::context::Context;
use crate::liveness::agent_is_live;
use crate::messages::{Assign, Journal, RecordedEffect, StateRequirement};
use crate::persist::leases::{self, IN_FLIGHT};
use crate::persist::transitions::{
    self, insert_event, update_task_kind, Claim, Guard, NewEvent, TaskRow, TASK_ROW,
};
use crate::provenance::{assigner, mint_token_as, MintTask};
use crate::signals;
use crate::transport::{hand_over, Handover};

/// The pickup watchdog's budget: the original dispatch plus ONE redelivery. Failed handoffs
/// (redis down, a webhook that is not delivered) count, or a broken transport never fails.
pub const MAX_DISPATCH_ATTEMPTS: i16 = 2;

/// How often a workflow is sent again after its agent died before it ends LOST: an agent that
/// dies every time (a crashing driver, an input that kills it) must not resume it forever.
pub const MAX_RESUMES: i32 = 3;

/// A delayed task nobody has handed over yet (`WAITING_Q`), on alias `t`: waiting, not
/// undelivered. Every deadline that falls back to `created_at` for a never-dispatched row steps
/// over it; [`dispatch_due_tasks`] owns it until its first dispatch.
pub const WAITING: &str = "(t.not_before IS NOT NULL AND t.dispatch_attempts = 0)";

/// A virtual higher-order wrapper, on alias `t`: never dispatched, its fate is its child's.
const HIGHER_ORDER: &str = "EXISTS (SELECT 1 FROM facade_implementation hi
                                     WHERE hi.id = t.implementation_id
                                       AND hi.higher_order_for_id IS NOT NULL)";

/// A genuinely live agent on alias `a` (`live_agent_q`), `$n` being the stale cutoff. Written
/// null-safe, so its negation keeps an agent that never reported a heartbeat.
fn live_agent(cutoff_param: &str) -> String {
    format!("(a.connected AND a.last_seen IS NOT NULL AND a.last_seen > {cutoff_param})")
}

/// The oldest heartbeat that still counts as live, by the application clock.
fn stale_cutoff(ctx: &Context, now: DateTime<Utc>) -> DateTime<Utc> {
    now - chrono::Duration::from_std(ctx.settings.agent_stale_after)
        .unwrap_or(chrono::Duration::MAX)
}

fn ago(now: DateTime<Utc>, window: std::time::Duration) -> DateTime<Utc> {
    now - chrono::Duration::from_std(window).unwrap_or(chrono::Duration::MAX)
}

/// The provenance token of an Assign the server sends again (`mint_token_for_task` from the
/// task's caller, as `_build_assign` does). `Err` is a refusal (a strict policy, no key): the
/// Assign cannot be rebuilt. A task without a caller identity goes without a token; whether it
/// can be sent at all is decided where its Assign is built.
pub async fn redispatch_token(ctx: &Context, task: i64) -> Result<Option<String>, String> {
    redispatch_token_as(ctx, task, None).await
}

/// [`redispatch_token`], its actor presenting through the client `presenter` (a person's app)
/// rather than the agent's own.
pub async fn redispatch_token_as(
    ctx: &Context,
    task: i64,
    presenter: Option<&str>,
) -> Result<Option<String>, String> {
    #[derive(sqlx::FromRow)]
    struct Source {
        parent_id: Option<i64>,
        implementation_id: Option<i64>,
        agent_id: Option<i64>,
        args: Option<Json<Map<String, Value>>>,
        caller_id: Option<i64>,
        user_id: Option<i64>,
        client_id: Option<i64>,
        organization_id: Option<i64>,
    }
    let mut conn = ctx.db.acquire().await.map_err(|e| e.to_string())?;
    let source: Source = sqlx::query_as(
        "SELECT t.parent_id, t.implementation_id, t.agent_id, t.args, t.caller_id, c.user_id, c.client_id, c.organization_id
           FROM facade_task t LEFT JOIN facade_caller c ON c.id = t.caller_id WHERE t.id = $1",
    )
    .bind(task)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    let (Some(implementation_id), Some(agent_id), Some(user), Some(client), Some(organization)) = (
        source.implementation_id,
        source.agent_id,
        source.user_id,
        source.client_id,
        source.organization_id,
    ) else {
        return Ok(None);
    };
    // A root's caller counts as human by its roles: the stored ones, as a child's root does.
    let roles = match source.caller_id {
        Some(caller) => crate::provenance::principal::roles_for_caller(&mut *conn, caller)
            .await
            .map_err(|e| e.to_string())?,
        None => vec![],
    };
    let caller = CallerContext::load(&mut *conn, user, client, Some(organization), roles)
        .await
        .map_err(|e| e.to_string())?;
    let args = source.args.map(|Json(args)| args).unwrap_or_default();
    let minted = MintTask {
        id: task.to_string(),
        parent_id: source.parent_id,
        implementation_id,
        agent_id,
        args: &args,
    };
    mint_token_as(&mut conn, &ctx.settings, &minted, &caller, presenter)
        .await
        .map_err(|e| e.to_string())
}

/// Fail the live probes of an agent that is gone (`probe_event_backend.fail_all_for_agent`).
/// Returns the number failed.
pub async fn fail_probes_for_agent(ctx: &Context, agent: i64) -> usize {
    match crate::probes::persist::fail_all_for_agent(ctx, agent).await {
        Ok(failed) => failed,
        Err(e) => {
            tracing::error!(agent, "failing the probes of a gone agent failed: {e}");
            0
        }
    }
}

/// What the Assign of a task sent again is built from.
#[derive(sqlx::FromRow)]
struct AssignSource {
    args: Option<Json<Map<String, Value>>>,
    reference: String,
    capture: bool,
    step: bool,
    resolution_id: Option<i64>,
    agent_id: i64,
    parent_id: Option<i64>,
    root_id: Option<i64>,
    implementation_id: Option<i64>,
    interface: Option<String>,
    execution: Option<String>,
    action_hash: String,
    user_sub: Option<String>,
    org_identifier: Option<String>,
    state_requires: Option<Json<Vec<StateRequirement>>>,
    traceparent: Option<String>,
}

/// Rebuild the Assign of a task sent again, or `None` (`_build_redispatch_assign_sync`): when it
/// lacks the identity to send it as (no implementation, no caller) or provenance refuses. A
/// workflow's Assign carries its journal (`resume`), which its resumed run replays.
pub async fn build_redispatch_assign(
    ctx: &Context,
    task: i64,
) -> Result<Option<Assign>, sqlx::Error> {
    let source: Option<AssignSource> = sqlx::query_as(
        "SELECT t.args, t.reference, t.capture, t.step, t.resolution_id, t.parent_id, t.root_id, t.agent_id,
                t.implementation_id, i.interface, i.execution, a.hash AS action_hash,
                u.sub AS user_sub, o.identifier AS org_identifier, t.state_requires,
                t.traceparent
           FROM facade_task t
           JOIN facade_action a ON a.id = t.action_id
           LEFT JOIN facade_implementation i ON i.id = t.implementation_id
           LEFT JOIN facade_caller c ON c.id = t.caller_id
           LEFT JOIN authentikate_user u ON u.id = c.user_id
           LEFT JOIN authentikate_organization o ON o.id = c.organization_id
          WHERE t.id = $1",
    )
    .bind(task)
    .fetch_optional(&ctx.db)
    .await?;
    let Some(source) = source else {
        return Ok(None);
    };
    let (Some(implementation), Some(interface), Some(user), Some(org)) = (
        source.implementation_id,
        source.interface,
        source.user_sub,
        source.org_identifier,
    ) else {
        return Ok(None);
    };
    let assigner = assigner(&mut *ctx.db.acquire().await?, source.parent_id, &user).await?;
    let token = match redispatch_token(ctx, task).await {
        Ok(token) => token,
        Err(refusal) => {
            tracing::warn!(task, "provenance refused a redispatch token: {refusal}");
            return Ok(None);
        }
    };
    let resume = if source.execution.as_deref() == Some("WORKFLOW") {
        Some(journal(ctx, task).await?)
    } else {
        None
    };
    Ok(Some(Assign {
        id: None,
        interface,
        task: task.to_string(),
        root: source.root_id.map(|id| id.to_string()),
        parent: source.parent_id.map(|id| id.to_string()),
        resolution: source.resolution_id.map(|id| id.to_string()),
        step: source.step.then_some(true),
        probe: false,
        capture: Some(source.capture),
        reference: Some(source.reference),
        args: source.args.map(|args| args.0).unwrap_or_default(),
        message: None,
        user,
        assigner,
        org,
        action: source.action_hash,
        implementation: implementation.to_string(),
        token,
        // Sent again as it was first: a redelivered task stays in the trace it was assigned in.
        traceparent: source.traceparent,
        resume,
        // Sent again with every dispatch: a held, delayed or redelivered task is tested as
        // its first send would have been.
        state_requires: source.state_requires.map(|r| r.0).unwrap_or_default(),
        held_locks: crate::locks::under(&ctx.db, source.parent_id, source.agent_id).await?,
    }))
}

/// What a workflow recorded (`_journal_sync`): its effects by key, in the order recorded, the
/// keys of the calls it made, in the order of their steps, and the last step it took, counting
/// the steps its calls were made at. `code_changed` says whether its implementation's code is
/// still the code this run started on: information for the agent, which refuses a run that
/// takes another path whatever the code is.
pub async fn journal(ctx: &Context, task: i64) -> Result<Journal, sqlx::Error> {
    let last_event_step: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(step), 0) FROM facade_taskevent WHERE task_id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await?;
    let last_call_step: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(parent_step), 0) FROM facade_task WHERE parent_id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await?;
    let effects: Vec<(String, Option<String>, Option<Json<Value>>)> = sqlx::query_as(
        "SELECT key, effect, value FROM facade_taskevent
          WHERE task_id = $1 AND kind = 'EFFECT' AND key IS NOT NULL ORDER BY id",
    )
    .bind(task)
    .fetch_all(&ctx.db)
    .await?;
    let calls: Vec<String> = sqlx::query_scalar(
        "SELECT call_key FROM facade_task
          WHERE parent_id = $1 AND call_key IS NOT NULL ORDER BY parent_step, id",
    )
    .bind(task)
    .fetch_all(&ctx.db)
    .await?;
    let code_changed: bool = sqlx::query_scalar(
        "SELECT t.code_hash IS DISTINCT FROM i.code_hash
           FROM facade_task t LEFT JOIN facade_implementation i ON i.id = t.implementation_id
          WHERE t.id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await?;
    Ok(Journal {
        last_step: last_event_step.max(last_call_step).max(0) as u64,
        calls,
        code_changed,
        effects: effects
            .into_iter()
            .map(|(key, effect, value)| RecordedEffect {
                key,
                effect: effect.unwrap_or_default(),
                value: value.map(|v| v.0).unwrap_or(Value::Null),
            })
            .collect(),
    })
}

/// Fail an agent's in-flight work after a confirmed loss (`reconcile_orphaned_executor_work`).
/// Idempotent. A no-op while the agent is live: a reconnect in the meantime means the work is
/// being reclaimed, not orphaned. Asks [`agent_is_live`], never `connected` alone, so a
/// stuck-connected agent with an expired lease cannot make it a silent no-op.
pub async fn reconcile_orphaned_executor_work(
    ctx: &Context,
    agent: i64,
) -> Result<(), sqlx::Error> {
    let (connected, last_seen): (bool, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT connected, last_seen FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_one(&ctx.db)
            .await?;
    if agent_is_live(&ctx.settings, connected, last_seen, Utc::now()) {
        return Ok(());
    }
    let in_flight: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM facade_task t WHERE t.agent_id = $1 AND {IN_FLIGHT} ORDER BY t.id"
    ))
    .bind(agent)
    .fetch_all(&ctx.db)
    .await?;
    fail_and_cascade_inflight(ctx, &in_flight).await
}

/// End orphaned in-flight work LOST (`_fail_and_cascade_inflight`): its agent is gone, and with
/// it any way of knowing how the task ended. A workflow is sent again to resume instead.
///
/// The server re-runs nothing else on its own: whoever called decides, and the LOST event
/// carries what is known for that. Work the agent never picked up is left alone (not orphaned,
/// merely undelivered). Each task is claimed, so concurrent sweeps write one LOST per task.
pub async fn fail_and_cascade_inflight(ctx: &Context, tasks: &[i64]) -> Result<(), sqlx::Error> {
    for &task in tasks {
        let row: Option<Orphan> = sqlx::query_as(
            "SELECT t.latest_event_kind, t.picked_up_at,
                    COALESCE(i.execution = 'WORKFLOW', false), t.on_lost
               FROM facade_task t LEFT JOIN facade_implementation i ON i.id = t.implementation_id
              WHERE t.id = $1",
        )
        .bind(task)
        .fetch_optional(&ctx.db)
        .await?;
        let Some((kind, picked_up_at, workflow, on_lost)) = row else {
            continue;
        };
        if (kind == "QUEUED" || kind == "HELD") && picked_up_at.is_none() {
            continue; // undelivered (or held, never sent), not orphaned
        }
        // What the assign asked for; unasked, a workflow goes on and anything else ends
        // (`backend::lost_policy`, which checked the ask against the implementation).
        let again = match on_lost.as_deref() {
            Some(crate::backend::ON_LOST_FAIL) => None,
            Some(crate::backend::ON_LOST_RESTART) => Some(Again::Restart),
            Some(crate::backend::ON_LOST_RESUME) => workflow.then_some(Again::Resume),
            _ => workflow.then_some(Again::Resume),
        };
        if let Some(again) = again {
            if send_again(ctx, task, again).await? {
                continue;
            }
        }
        transitions::finalize_lost(
            ctx,
            task,
            "Its agent died while it ran; how it ended is unknown.",
            true,
            None,
            false,
        )
        .await?;
    }
    Ok(())
}

/// An orphaned task as the loss path reads it: its latest event, when it was picked up, whether
/// it is a workflow, and what its assign asked for should its agent be lost.
type Orphan = (String, Option<DateTime<Utc>>, bool, Option<String>);

/// How a task whose agent was lost is sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Again {
    /// A workflow, with its journal: it goes on from what it recorded.
    Resume,
    /// From the start, as its caller asked for an action declared safe to run twice.
    Restart,
}

/// Send a task whose agent died again (`_aresume_workflow`): a workflow with its journal, to go
/// on; a task its caller asked to be restarted, as it was first sent.
///
/// A workflow is resumed whatever its code is now: its journal lists the calls it made, and the
/// agent refuses a resumed run that makes another. Either ends LOST after [`MAX_RESUMES`].
/// Returns whether it was handled (sent again, or lost for that reason); `false` leaves it to
/// the plain LOST.
async fn send_again(ctx: &Context, task: i64, again: Again) -> Result<bool, sqlx::Error> {
    let (resumes, agent, limit): (i32, i64, Option<i32>) =
        sqlx::query_as("SELECT resumes, agent_id, max_resumes FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await?;
    // What the assign allowed; unasked, the server's own limit.
    if resumes >= limit.unwrap_or(MAX_RESUMES) {
        let reason = format!("Sent again {resumes} times, and its agent died each time.");
        transitions::finalize_lost(ctx, task, &reason, true, None, false).await?;
        return Ok(true);
    }
    let Some(assign) = build_redispatch_assign(ctx, task).await? else {
        return Ok(false);
    };
    // One transaction: queued again and its new assign, or neither.
    let mut tx = ctx.db.begin().await?;
    let claimed = transitions::claim_in(
        &mut tx,
        task,
        &Claim {
            skip_if_kind: Some("QUEUED"),
            extra: Some(
                "picked_up_at = NULL, dispatched_at = $2, dispatch_attempts = 1, resumes = resumes + 1",
            ),
            event: Some(NewEvent {
                message: Some(
                    match again {
                        Again::Resume => "Its agent died: the workflow is sent again, to resume from what it recorded.",
                        Again::Restart => "Its agent died: the task is run again from the start, as its caller asked.",
                    }
                    .into(),
                ),
                ..NewEvent::default()
            }),
            ..Claim::to("QUEUED")
        },
    )
    .await?;
    let Some(event) = claimed else {
        return Ok(true);
    };
    if matches!(again, Again::Resume) {
        crate::locks::resumed(&mut tx, task).await?;
    }
    // The assign it was first given may still wait unacknowledged: only the new one counts.
    crate::consumers::agent_queue::withdraw_assigns(&mut *tx, agent, task).await?;
    let handover = hand_over(&mut tx, agent, assign).await?;
    tx.commit().await?;
    signals::task_saved(ctx, task, false).await;
    if let Some(event) = event {
        signals::task_event_created(ctx, event).await;
    }
    crate::backend::handed_over(ctx, task, agent, handover).await;
    Ok(true)
}

/// The reaper's beat for [`forgive_outage`].
const AGENTS_BEAT: &str = "agents";

/// Whether nobody ran `beat` for a while (takt was away, or its database), or ever did; writes
/// the beat. An absence counts against whoever was absent only while somebody was watching.
pub async fn was_away(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    beat: &str,
) -> Result<bool, sqlx::Error> {
    let gap: Option<f64> = sqlx::query_scalar(
        "WITH previous AS (SELECT at FROM facade_sweepbeat WHERE name = $1),
              written AS (
                INSERT INTO facade_sweepbeat (name, at) VALUES ($1, now())
                ON CONFLICT (name) DO UPDATE SET at = now()
              )
         SELECT EXTRACT(EPOCH FROM now() - at)::float8 FROM previous",
    )
    .bind(beat)
    .fetch_optional(conn)
    .await?;
    let outage = ctx.settings.sweep_interval.as_secs_f64() * 3.0;
    Ok(gap.is_none_or(|gap| gap > outage))
}

/// After an outage of takt's own, every socket agent that was connected, or has work under way,
/// counts as seen just now: it could not reach anyone, and has the whole window to come back
/// before its work is given up. Ahead of the agent sweeps; how many were forgiven.
pub async fn forgive_outage(ctx: &Context) -> Result<usize, sqlx::Error> {
    let mut tx = ctx.db.begin().await?;
    let mut forgiven = 0;
    if was_away(&mut tx, ctx, AGENTS_BEAT).await? {
        forgiven = sqlx::query(&format!(
            "UPDATE facade_agent a SET last_seen = $1
              WHERE a.kind = 'WEBSOCKET' AND (a.last_seen < $1 OR a.last_seen IS NULL)
                AND (a.connected OR EXISTS (
                      SELECT 1 FROM facade_task t WHERE t.agent_id = a.id AND {IN_FLIGHT}))"
        ))
        .bind(Utc::now())
        .execute(&mut *tx)
        .await?
        .rows_affected();
    }
    tx.commit().await?;
    Ok(forgiven as usize)
}

/// Ends whose second half is missing, because the backend that wrote the first died: an end is
/// committed, and what follows from it is written after.
///
/// * a higher-order child (or a move's repeat) ended, and its wrapper was not told;
/// * a task ended, and its children still held for a decision were not cancelled.
///
/// Both are what the end itself would have done, and do nothing once it has. Returns the count.
pub async fn finish_ends(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    // Long enough that the backend that wrote the end is not in the middle of it.
    let cutoff = ago(Utc::now(), std::time::Duration::from_secs(10));
    let untold: Vec<(i64, String, Option<String>)> = sqlx::query_as(
        "SELECT c.id, c.latest_event_kind,
                (SELECT e.message FROM facade_taskevent e
                  WHERE e.task_id = c.id AND e.kind = c.latest_event_kind ORDER BY e.id DESC LIMIT 1)
           FROM facade_task p
           JOIN facade_implementation i ON i.id = p.implementation_id
           JOIN facade_task c ON c.parent_id = p.id AND c.is_higher_order_child
          WHERE p.is_done = false AND p.latest_event_kind <> 'HELD'
            AND c.is_done AND c.finished_at < $1
            AND (i.higher_order_for_id IS NOT NULL OR i.id = c.implementation_id)
            AND NOT EXISTS (SELECT 1 FROM facade_task later
                             WHERE later.parent_id = p.id AND later.is_higher_order_child
                               AND later.id > c.id)
          ORDER BY c.id LIMIT $2",
    )
    .bind(cutoff)
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let orphaned: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT p.id FROM facade_task c JOIN facade_task p ON p.id = c.parent_id
          WHERE c.is_done = false AND c.latest_event_kind = 'HELD' AND c.dispatch_attempts = 0
            AND c.picked_up_at IS NULL AND p.is_done AND p.finished_at < $1
          LIMIT $2",
    )
    .bind(cutoff)
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    for (child, kind, message) in &untold {
        transitions::unfold_to_higher_order(
            ctx,
            *child,
            kind,
            None,
            message.as_deref(),
            Some(true),
        )
        .await?;
    }
    for parent in &orphaned {
        crate::holds::settle_held_children(ctx, *parent).await?;
    }
    Ok(untold.len() + orphaned.len())
}

/// Fail the work of websocket agents that disconnected and stayed gone past the grace
/// (`reconcile_disconnected_agents`). This IS the grace window: a clean disconnect records
/// `connected=false` and `last_seen`, and whichever backend first sees that age past the grace
/// fails the work. Webhook agents have no socket and are not swept here. Returns the count.
pub async fn reconcile_disconnected_agents(ctx: &Context) -> Result<usize, sqlx::Error> {
    let cutoff = ago(Utc::now(), ctx.settings.grace);
    let agents: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT t.agent_id FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id
          WHERE {IN_FLIGHT} AND a.kind = 'WEBSOCKET' AND a.connected = false
            AND (a.last_seen < $1 OR a.last_seen IS NULL)"
    ))
    .bind(cutoff)
    .fetch_all(&ctx.db)
    .await?;
    for &agent in &agents {
        reconcile_orphaned_executor_work(ctx, agent).await?;
    }
    Ok(agents.len())
}

/// Heal websocket agents whose `connected` is stuck true past the stale window
/// (`reconcile_stale_agents`): a killed worker never runs its disconnect. Revoke the lease, fail
/// the agent's probes, and reconcile its orphaned work. Only the backend whose revoke wins goes
/// on, so N sweeping backends heal each agent once. Returns the number healed.
pub async fn reconcile_stale_agents(ctx: &Context) -> Result<usize, sqlx::Error> {
    let cutoff = stale_cutoff(ctx, Utc::now());
    let stale: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_agent
          WHERE kind = 'WEBSOCKET' AND connected AND (last_seen < $1 OR last_seen IS NULL)",
    )
    .bind(cutoff)
    .fetch_all(&ctx.db)
    .await?;
    let mut healed = 0;
    for agent in stale {
        if !leases::revoke_lease(ctx, agent).await? {
            continue; // another backend's sweep (or a reconnect) got there first
        }
        fail_probes_for_agent(ctx, agent).await; // probes fail fast, no grace
        reconcile_orphaned_executor_work(ctx, agent).await?;
        healed += 1;
    }
    Ok(healed)
}

/// Act on control deadlines (`Task.interrupt_at`) that have passed (`escalate_due_controls`):
///
/// * an unconfirmed **interrupt** is finalized INTERRUPTED: the server stops waiting;
/// * an unconfirmed **cancel** is escalated to an interrupt;
/// * any other instruct (a resume after the cancel) superseded the deadline: it is dropped.
///
/// The claim is a compare-and-set on the deadline itself: whichever backend clears
/// `interrupt_at` owns the escalation, so N sweeping backends interrupt once. Returns the count.
///
/// A deadline measures an agent that has the command and does not act on it. While a socket
/// agent is away the command only waits for it (it is kept until acknowledged), so its tasks
/// are left alone here: the agent gets the command when it is back, and one that never comes
/// back is the disconnect path's.
pub async fn escalate_due_controls(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    let now = Utc::now();
    let due: Vec<(i64, DateTime<Utc>, String)> = sqlx::query_as(&format!(
        "SELECT t.id, t.interrupt_at, t.latest_instruct_kind
           FROM facade_task t LEFT JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.is_done = false AND t.interrupt_at < $1
            AND (a.id IS NULL OR a.kind IN ('WEBHOOK', 'HUMAN', 'THING') OR {live})
          ORDER BY t.interrupt_at LIMIT $2",
        live = live_agent("$3"),
    ))
    .bind(now)
    .bind(limit)
    .bind(stale_cutoff(ctx, now))
    .fetch_all(&ctx.db)
    .await?;
    let mut handled = 0;
    for (task, deadline, instruct) in due {
        if instruct == "INTERRUPT" {
            let still_due = move |row: &TaskRow| row.interrupt_at == Some(deadline);
            if transitions::finalize_terminal(
                ctx,
                task,
                "INTERRUPTED",
                "Interrupt was never confirmed by the agent — finalized by the server.",
                None,
                Guard {
                    only_if: Some(&still_due),
                    extra: Some("interrupt_at = NULL"),
                    skip_locked: true,
                },
            )
            .await?
            {
                handled += 1;
            }
            continue;
        }
        let cleared = sqlx::query(
            "UPDATE facade_task SET interrupt_at = NULL
              WHERE id = $1 AND is_done = false AND interrupt_at = $2",
        )
        .bind(task)
        .bind(deadline)
        .execute(&ctx.db)
        .await?
        .rows_affected();
        if cleared == 0 {
            continue; // another backend took it, or the task went terminal meanwhile
        }
        handled += 1;
        if instruct == "CANCEL" {
            if let Err(e) = escalate_to_interrupt(ctx, task).await {
                tracing::error!(task, "escalating to an interrupt failed: {e}");
            }
        }
    }
    Ok(handled)
}

/// A cancel's deadline passed unconfirmed: interrupt the task instead (`_escalate_to_interrupt`,
/// through the control backend's interrupt). A no-op once it is terminal.
pub async fn escalate_to_interrupt(
    ctx: &Context,
    task: i64,
) -> Result<(), crate::backend::BackendError> {
    let done: Option<bool> = sqlx::query_scalar("SELECT is_done FROM facade_task WHERE id = $1")
        .bind(task)
        .fetch_optional(&ctx.db)
        .await?;
    if done != Some(false) {
        return Ok(()); // the cancel confirmed (or the task ended otherwise) before the deadline
    }
    crate::backend::interrupt(ctx, &task.to_string(), None)
        .await
        .map(|_| ())
}

/// What the pickup watchdog decided for one task (`_decide_unpicked_sync`).
enum Unpicked {
    /// No longer a candidate, or another backend holds it.
    Skip,
    /// Finalized here with this kind.
    Finalized(&'static str),
    /// Stamped for redelivery; the Assign is pushed after the commit.
    Redeliver(Box<Assign>, i64),
}

/// End a locked task in the transaction that holds its lock: the claim's writes, without the
/// claim (it would lock the row again).
async fn finalize_locked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    kind: &str,
    message: &str,
    value: Option<Value>,
) -> Result<i64, sqlx::Error> {
    update_task_kind(tx, task, kind, true).await?;
    insert_event(
        &mut **tx,
        task,
        kind,
        &NewEvent {
            message: Some(message.to_owned()),
            value,
            ..NewEvent::default()
        },
    )
    .await
}

/// Decide, under the row lock, what happens to one task nobody picked up.
async fn decide_unpicked(
    ctx: &Context,
    task: i64,
    cutoff: DateTime<Utc>,
) -> Result<Unpicked, sqlx::Error> {
    let mut tx = ctx.db.begin().await?;
    let row: Option<TaskRow> = sqlx::query_as(&format!(
        "SELECT {TASK_ROW} FROM facade_task WHERE id = $1 FOR UPDATE SKIP LOCKED"
    ))
    .bind(task)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(Unpicked::Skip);
    };
    if row.is_done || row.picked_up_at.is_some() || row.latest_event_kind != "QUEUED" {
        return Ok(Unpicked::Skip);
    }
    if row.is_waiting() {
        return Ok(Unpicked::Skip); // not due yet: dispatch_due_tasks owns it
    }
    if row.pickup_clock() >= cutoff {
        return Ok(Unpicked::Skip); // re-dispatched, or its clock restarted, since the scan
    }

    // A control op already targeted it: the agent never had the task, so there is nothing to
    // wind down. Honour the request instead of redelivering the Assign.
    let finalized = match row.latest_instruct_kind.as_str() {
        "CANCEL" => Some((
            "CANCELLED",
            "Cancelled before any agent picked the task up.",
        )),
        "INTERRUPT" => Some((
            "INTERRUPTED",
            "Interrupted before any agent picked the task up.",
        )),
        _ => None,
    };
    let lost = |reason: &'static str| ("LOST", reason);
    let (outcome, assign) = if let Some(finalized) = finalized {
        (Some(finalized), None)
    } else if row.dispatch_attempts >= MAX_DISPATCH_ATTEMPTS {
        (
            Some(lost(
                "Never picked up: the agent did not report on this task after it was redelivered.",
            )),
            None,
        )
    } else {
        // Never picked up means never STARTED, which an agent reports before anything else:
        // sending it again is safe, whatever the implementation's effects.
        match build_redispatch_assign(ctx, task).await? {
            None => (
                Some(lost(
                    "Never picked up, and the Assign could not be rebuilt for redelivery.",
                )),
                None,
            ),
            Some(assign) => (None, Some(assign)),
        }
    };

    if let Some((kind, message)) = outcome {
        // Nothing ran, so whoever decides may safely send it again.
        let value = if kind == "LOST" {
            Some(transitions::lost_details(&ctx.db, task, false, message).await?)
        } else {
            None
        };
        let event = finalize_locked(&mut tx, task, kind, message, value).await?;
        tx.commit().await?;
        signals::task_saved(ctx, task, false).await;
        signals::task_event_created(ctx, event).await;
        return Ok(Unpicked::Finalized(kind));
    }

    let assign = assign.expect("an Assign to redeliver");
    sqlx::query(
        "UPDATE facade_task SET dispatched_at = $2, dispatch_attempts = dispatch_attempts + 1,
                revision = revision + 1, updated_at = now()
          WHERE id = $1",
    )
    .bind(task)
    .bind(Utc::now())
    .execute(&mut *tx)
    .await?;
    let event = insert_event(
        &mut *tx,
        task,
        "QUEUED",
        &NewEvent {
            message: Some(
                "No report from the agent within the pickup deadline — Assign redelivered.".into(),
            ),
            ..NewEvent::default()
        },
    )
    .await?;
    tx.commit().await?;
    signals::task_saved(ctx, task, false).await;
    signals::task_event_created(ctx, event).await;
    Ok(Unpicked::Redeliver(Box::new(assign), row.agent_id))
}

/// The pickup watchdog: no task waits forever for an agent that looks alive
/// (`reconcile_unpicked_tasks`).
///
/// The pickup watchdog, for agents that take work over HTTP only. A hook's response is the only
/// acknowledgement there is, so a task its endpoint reported nothing on within the pickup
/// deadline is sent once more; silent again, it ends LOST.
///
/// A socket agent has none: its assign is kept until the agent acknowledges it, the
/// acknowledgement is the pickup (`picked_up_at`), and nothing is ever sent a second time as a
/// new command. What became of an acknowledged task is its agent's to report and its caller's
/// to ask ([`crate::inquiry`]). Returns the number acted on.
pub async fn reconcile_unpicked_tasks(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    if ctx.settings.pickup_deadline.is_zero() {
        return Ok(0);
    }
    let now = Utc::now();
    let cutoff = ago(now, ctx.settings.pickup_deadline);
    let candidates: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.is_done = false AND t.picked_up_at IS NULL AND t.latest_event_kind = 'QUEUED'
            AND (t.dispatched_at < $1 OR (t.dispatched_at IS NULL AND t.created_at < $1))
            AND a.kind = 'WEBHOOK'
            AND NOT {HIGHER_ORDER} AND NOT {WAITING}
          ORDER BY t.created_at LIMIT $2",
    ))
    .bind(cutoff)
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let mut acted = 0;
    for task in candidates {
        match decide_unpicked(ctx, task, cutoff).await? {
            Unpicked::Skip => continue,
            Unpicked::Redeliver(assign, agent) => {
                crate::backend::dispatch(ctx, task, agent, *assign).await;
            }
            Unpicked::Finalized(kind) => {
                transitions::unfold_to_higher_order(ctx, task, kind, None, None, None).await?;
            }
        }
        acted += 1;
    }
    Ok(acted)
}

/// A socket agent's assign waits among its commands until the agent acknowledges it, however
/// long that takes. One that is not there cannot arrive: this process died between the task's
/// commit and the command's. Such a task ends LOST, so that it is an outcome somebody hears of
/// and not a wait without end (`reconcile_unreachable_assigns`). Nothing is sent again: that is
/// its caller's to decide.
///
/// Sound because a `COMMAND_ACK` records the pickup in the statement that forgets the command:
/// a task that is neither picked up nor among the commands was never acknowledged. Returns the
/// number ended.
pub async fn reconcile_unreachable_assigns(
    ctx: &Context,
    limit: i64,
) -> Result<usize, sqlx::Error> {
    if ctx.settings.pickup_deadline.is_zero() {
        return Ok(0);
    }
    let cutoff = ago(Utc::now(), ctx.settings.pickup_deadline);
    let candidates: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.is_done = false AND t.picked_up_at IS NULL AND t.latest_event_kind = 'QUEUED'
            AND (t.dispatched_at < $1 OR (t.dispatched_at IS NULL AND t.created_at < $1))
            AND a.kind = 'WEBSOCKET'
            AND NOT {HIGHER_ORDER} AND NOT {WAITING}
            AND NOT EXISTS (SELECT 1 FROM facade_command c
                             WHERE c.task = t.id AND c.kind = 'ASSIGN' AND c.agent_id = t.agent_id)
          ORDER BY t.id LIMIT $2",
    ))
    .bind(cutoff)
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let unreachable = move |row: &TaskRow| {
        row.picked_up_at.is_none()
            && row.latest_event_kind == "QUEUED"
            && !row.is_waiting()
            && row.pickup_clock() < cutoff
    };
    let mut ended = 0;
    for task in candidates {
        if transitions::finalize_lost(
            ctx,
            task,
            "Its assign never reached its agent's commands, so the agent could not have been given it.",
            false,
            Some(&unreachable),
            true,
        )
        .await?
        {
            ended += 1;
        }
    }
    Ok(ended)
}

/// Claim one due delayed task for its first dispatch, under the row lock (`_claim_due_sync`):
/// `None` to skip, `Some(None)` when it was finalized CRITICAL, `Some(Some(..))` to dispatch
/// after the commit.
async fn claim_due(
    ctx: &Context,
    task: i64,
) -> Result<Option<Option<(Handover, i64)>>, sqlx::Error> {
    let mut tx = ctx.db.begin().await?;
    let row: Option<TaskRow> = sqlx::query_as(&format!(
        "SELECT {TASK_ROW} FROM facade_task WHERE id = $1 FOR UPDATE SKIP LOCKED"
    ))
    .bind(task)
    .fetch_optional(&mut *tx)
    .await?;
    let now = Utc::now();
    let Some(row) = row.filter(|row| {
        // A held one waits for its decision (a task trigger held it), however due.
        !row.is_done
            && row.is_waiting()
            && row.latest_event_kind != "HELD"
            && row.not_before.is_some_and(|due| due <= now)
    }) else {
        return Ok(None);
    };
    // Checked when it was scheduled, checked again now: its agent, or one its dependencies
    // were bound to, may have been blocked since.
    let blocked: Vec<i64> = sqlx::query_scalar(
        "SELECT a.id FROM facade_agent a
          WHERE a.blocked
            AND (a.id = $2 OR a.id::text IN (
                   SELECT jsonb_path_query(COALESCE(t.dependencies, '{}'::jsonb),
                                           'strict $.**.agent') #>> '{}'
                     FROM facade_task t WHERE t.id = $1))
          ORDER BY a.id",
    )
    .bind(task)
    .bind(row.agent_id)
    .fetch_all(&mut *tx)
    .await?;
    if !blocked.is_empty() {
        let ids: Vec<String> = blocked.iter().map(i64::to_string).collect();
        let reason = format!(
            "Due, but agent {} is blocked: reassign the task, or unblock the agent.",
            ids.join(", ")
        );
        let event = finalize_locked(&mut tx, task, "CRITICAL", &reason, None).await?;
        tx.commit().await?;
        signals::task_saved(ctx, task, false).await;
        signals::task_event_created(ctx, event).await;
        return Ok(Some(None));
    }
    let Some(assign) = build_redispatch_assign(ctx, task).await? else {
        let event = finalize_locked(
            &mut tx,
            task,
            "CRITICAL",
            "Due, but the Assign could not be built (no caller identity, or the provenance policy refused).",
            None,
        )
        .await?;
        tx.commit().await?;
        signals::task_saved(ctx, task, false).await;
        signals::task_event_created(ctx, event).await;
        return Ok(Some(None));
    };
    // From here on it is an ordinary dispatched task: the pickup watchdog's clock starts now.
    sqlx::query(
        "UPDATE facade_task SET dispatched_at = $2, dispatch_attempts = 1,
                revision = revision + 1, updated_at = now()
          WHERE id = $1",
    )
    .bind(task)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let handover = hand_over(&mut tx, row.agent_id, assign).await?;
    tx.commit().await?;
    signals::task_saved(ctx, task, false).await;
    Ok(Some(Some((handover, row.agent_id))))
}

/// Hand over delayed tasks whose `not_before` has passed (`dispatch_due_tasks`); a task fires
/// at most one sweep interval late. Cancelled-before-due tasks are already terminal. Returns the
/// number acted on.
pub async fn dispatch_due_tasks(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_task
          WHERE is_done = false AND dispatch_attempts = 0 AND not_before <= $1
            AND latest_event_kind <> 'HELD'
          ORDER BY not_before LIMIT $2",
    )
    .bind(Utc::now())
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let mut acted = 0;
    for task in due {
        if hold_waiting(ctx, task).await? {
            acted += 1;
            continue;
        }
        if crate::carry::ready(&ctx.db, task).await?.is_some() {
            continue; // unusable since a moment ago: the next sweep holds it
        }
        match claim_due(ctx, task).await? {
            None => continue,
            Some(None) => {}
            Some(Some((handover, agent))) => {
                crate::backend::handed_over(ctx, task, agent, handover).await;
            }
        }
        acted += 1;
    }
    Ok(acted)
}

/// Hold a due task that waits on something (RFC-2), once: people of `mustConfirm` bookings who
/// have not accepted, places its implementation requires that are unmet. It is released when
/// nothing is missing any more ([`release_met`]), or by approving it anyway. Whether it was held.
async fn hold_waiting(ctx: &Context, task: i64) -> Result<bool, sqlx::Error> {
    let held_before: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_taskevent e
                         WHERE e.task_id = $1 AND e.kind = 'HELD'
                           AND e.value -> 'cause' ->> 'kind' = 'waiting')",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await?;
    // Approved as it was; a carry still needs its route.
    if held_before && !crate::carry::is_waiting(&ctx.db, task).await? {
        return Ok(false);
    }
    let people = crate::place_requires::unconfirmed(&ctx.db, task).await?;
    let places = crate::place_requires::unmet_for_task(&ctx.db, task).await?;
    if people.is_empty() && places.is_empty() {
        return Ok(false);
    }
    let mut message = places.join(" ");
    if !people.is_empty() {
        message = format!("Waiting for {} to confirm. {message}", people.join(", "));
    }
    match crate::scheduling::hold(
        ctx,
        task,
        serde_json::json!({"kind": "waiting", "people": people, "places": places}),
        message.trim().to_owned(),
    )
    .await
    {
        Ok(held) => Ok(held),
        Err(e) => {
            tracing::warn!(task, "could not hold a waiting task: {e}");
            Ok(false)
        }
    }
}

/// Release tasks held for what was missing (`hold_waiting`) once nothing is: the person who put
/// the holder in place, or accepted, lets it run without anyone deciding. Returns the count.
pub async fn release_met(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    let waiting: Vec<i64> = sqlx::query_scalar(
        "SELECT t.id FROM facade_task t
          WHERE t.is_done = false AND t.latest_event_kind = 'HELD'
            AND (SELECT e.value -> 'cause' ->> 'kind' FROM facade_taskevent e
                  WHERE e.task_id = t.id AND e.kind = 'HELD' ORDER BY e.id DESC LIMIT 1) = 'waiting'
          ORDER BY t.id LIMIT $1",
    )
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let mut released = 0;
    for task in waiting {
        if !crate::place_requires::unconfirmed(&ctx.db, task)
            .await?
            .is_empty()
            || !crate::place_requires::unmet_for_task(&ctx.db, task)
                .await?
                .is_empty()
        {
            continue;
        }
        match crate::holds::release_met(ctx, task).await {
            Ok(()) => released += 1,
            Err(e) => tracing::warn!(task, "could not release a task whose wait is over: {e}"),
        }
    }
    Ok(released)
}

/// End work that waited past the disconnected expiry on an agent that never came back
/// (`expire_disconnected_tasks`). Undelivered `QUEUED` tasks of an agent that is not live stay
/// open that long (it may return and pick them up), then end LOST: nothing ran. Zero never
/// expires. Returns the count.
pub async fn expire_disconnected_tasks(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    if ctx.settings.disconnected_expiry.is_zero() {
        return Ok(0);
    }
    let now = Utc::now();
    let cutoff = ago(now, ctx.settings.disconnected_expiry);
    let undelivered: Vec<i64> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.is_done = false AND t.picked_up_at IS NULL AND t.latest_event_kind = 'QUEUED'
            AND a.kind = 'WEBSOCKET'
            AND (t.dispatched_at < $1 OR (t.dispatched_at IS NULL AND t.created_at < $1))
            AND NOT {live} AND NOT {HIGHER_ORDER} AND NOT {WAITING}
          ORDER BY t.id LIMIT $3",
        live = live_agent("$2"),
    ))
    .bind(cutoff)
    .bind(stale_cutoff(ctx, now))
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let still_undelivered = move |row: &TaskRow| {
        row.picked_up_at.is_none()
            && row.latest_event_kind == "QUEUED"
            && !row.is_waiting()
            && row.pickup_clock() < cutoff
    };
    let mut expired = 0;
    for task in undelivered {
        if transitions::finalize_lost(
            ctx,
            task,
            "The agent never came back to pick this task up.",
            false,
            Some(&still_undelivered),
            true,
        )
        .await?
        {
            expired += 1;
        }
    }
    Ok(expired)
}
