//! Held work: what waits for a person before it may go on, and the decision that releases it.
//!
//! Two things wait.
//!
//! - **A child an agent asks for.** Under an `ASK` run, an `ASSIGN_REQUEST` creates the child
//!   `HELD` and hands nothing to its agent. A person approves it (`decide`), and only then is
//!   its Assign sent, with the person's answer as its `message`. Denied, it ends `DENIED`
//!   without ever running. The agent that asked cannot get around this: it cannot set the
//!   policy, and it may not decide.
//! - **A task that holds itself** (`HELD` from its agent, a workflow's `hold`). It waits on its
//!   agent for the server's `DECIDE`, which carries the answer back. A denial does not end it.
//!
//! Whether a run asks is its `policy`: a root's is set on its GraphQL assign, and every child
//! takes its parent's. Under `AUTO` nothing waits: a child is dispatched at once, and a task's
//! own hold is approved by the server the moment it arrives. Children the server makes itself
//! (init hooks) are never held.
//!
//! The `HELD` event's `value` says what waits, for whoever decides. The prompt is the agent's
//! own words; next to it is what the server knows for certain:
//!
//! ```json
//! {"kind": "assign", "prompt": {"title", "description"} | null,
//!  "action": {"id", "name", "hash"}, "agent": {"id", "name"}, "args": {...},
//!  "caller_task": "<parent id>", "caller_agent": {"id", "name"}}
//! ```
//!
//! The parent (and the root, when it is another task) gets a `HELD` event too, with the same
//! value plus `"held": "<child id>"`: whoever follows the run sees that it waits, and which
//! task to decide. A task's own hold is `{"kind": "self", "prompt", "details"}`. `DECIDED` is
//! `{"approved", "answer", "auto", "user"}` on the held task and on whoever got its `HELD`;
//! `DENIED` is `{"answer", "user"}`.
//!
//! **The auto list.** A person may let an action through for good: an allowance
//! (`facade_actionallowance`) names an action by its app and key, optionally the action that asks
//! for it, and optionally the one run it holds under. A child an allowance covers is not held: it
//! is dispatched at once, with a `DECIDED` (`"auto": true, "allowance": {"id", "scope"}`) saying
//! why nobody was asked. An allowance is written with a decision (`decide`'s `remember`), by the
//! user the run is for, and it releases what else of that run already waits for the same answer.
//! It never answers a task's own hold.
//!
//! A task may hold on a blok (`HELD` with `blok`, an ask): the blok is made for the task
//! (`task_bloks`) and its materialization named in the hold (`"blok": "<id>"`). The person
//! answers through it, so `DECIDED` and `DECIDE` carry `values`, checked against the blok's
//! returns. Auto-mode cannot answer for a person: an ask waits under `AUTO` too.

use chrono::Utc;
use serde_json::{json, Map, Value};
use sqlx::{PgConnection, Postgres, Transaction};

use crate::backend::{parse_id, ActionRow, BackendError, BackendResult};
use crate::caller_context::CallerContext;
use crate::context::Context;
use crate::messages::{AssignPrompt, TaskBlok, ToAgent};
use crate::persist::reconcile::build_redispatch_assign;
use crate::persist::transitions::{self, insert_event, update_task_kind, Claim, NewEvent};
use crate::persist::PersistResult;
use crate::task_bloks;
use crate::{signals, transport};
use rekuest_core::values::validate_assignment_args;

/// An agent's children wait for a person.
pub const ASK: &str = "ASK";
/// Nothing waits (auto-mode).
pub const AUTO: &str = "AUTO";

/// A root's policy as its assign gives it: `ASK` unless it says `AUTO`.
pub fn root_policy(given: Option<&str>) -> BackendResult<&'static str> {
    match given.filter(|p| !p.is_empty()) {
        None | Some("ASK") => Ok(ASK),
        Some("AUTO") => Ok(AUTO),
        Some(other) => Err(BackendError::Refused(format!(
            "Unknown policy {other:?}: it is ASK or AUTO."
        ))),
    }
}

/// What an approval is remembered as (`decide`'s `remember`): the allowance it leaves behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remember {
    /// This action, whoever asks, for the rest of this run.
    Run,
    /// This action whenever the action that asked now asks again, in every run of the user.
    Asker,
    /// This action, whoever asks, in every run of the user.
    Always,
}

impl Remember {
    /// As the decision gives it: none, or `RUN`, `ASKER` or `ALWAYS`.
    pub fn parse(given: Option<&str>) -> BackendResult<Option<Self>> {
        match given.filter(|r| !r.is_empty()) {
            None => Ok(None),
            Some("RUN") => Ok(Some(Self::Run)),
            Some("ASKER") => Ok(Some(Self::Asker)),
            Some("ALWAYS") => Ok(Some(Self::Always)),
            Some(other) => Err(BackendError::Refused(format!(
                "Unknown remember {other:?}: it is RUN, ASKER or ALWAYS."
            ))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Run => "RUN",
            Self::Asker => "ASKER",
            Self::Always => "ALWAYS",
        }
    }
}

/// The rule that lets a child through unasked.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub(crate) struct Allowance {
    id: i64,
    run_id: Option<i64>,
}

impl Allowance {
    fn value(self) -> Value {
        json!({
            "id": self.id.to_string(),
            "scope": if self.run_id.is_some() { "run" } else { "always" },
        })
    }
}

/// The allowance of the user the run is for that covers `action` asked for by `parent`: the
/// run's own first, else a standing one. Matched by app and key, so any version of either.
pub(crate) async fn allowance_for(
    executor: impl sqlx::PgExecutor<'_>,
    root: i64,
    action: i64,
    parent: i64,
) -> Result<Option<Allowance>, sqlx::Error> {
    sqlx::query_as(
        "SELECT al.id, al.run_id
           FROM facade_task r
           JOIN facade_caller rc ON rc.id = r.caller_id
           JOIN facade_action a ON a.id = $2
           JOIN facade_task p ON p.id = $3
           JOIN facade_action pa ON pa.id = p.action_id
           JOIN facade_actionallowance al
             ON al.user_id = rc.user_id AND al.organization_id = rc.organization_id
            AND al.app_id = a.app_id AND al.key = a.key
          WHERE r.id = $1
            AND (al.run_id IS NULL OR al.run_id = r.id)
            AND (al.asker_app_id IS NULL
                 OR (al.asker_app_id = pa.app_id AND al.asker_key = pa.key))
          ORDER BY al.run_id NULLS LAST, al.id
          LIMIT 1",
    )
    .bind(root)
    .bind(action)
    .bind(parent)
    .fetch_optional(executor)
    .await
}

/// Write the allowance an approval of `task` is remembered as, for the user its run is for.
/// One that is already there stays as it is.
async fn remember_allowance(
    conn: &mut PgConnection,
    task: i64,
    remember: Remember,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO facade_actionallowance
                (user_id, organization_id, app_id, key, asker_app_id, asker_key, run_id, created_at)
         SELECT rc.user_id, rc.organization_id, a.app_id, a.key,
                CASE WHEN $2 THEN pa.app_id END, CASE WHEN $2 THEN pa.key END,
                CASE WHEN $3 THEN r.id END, now()
           FROM facade_task t
           JOIN facade_action a ON a.id = t.action_id
           JOIN facade_task r ON r.id = COALESCE(t.root_id, t.id)
           JOIN facade_caller rc ON rc.id = r.caller_id
           JOIN facade_task p ON p.id = t.parent_id
           JOIN facade_action pa ON pa.id = p.action_id
          WHERE t.id = $1
         ON CONFLICT DO NOTHING",
    )
    .bind(task)
    .bind(remember == Remember::Asker)
    .bind(remember == Remember::Run)
    .execute(conn)
    .await?;
    Ok(())
}

/// An agent's name as people see it: the one a user gave it, else the one it declares.
async fn agent_name(conn: &mut PgConnection, agent: i64) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(display_name, ''), name) FROM facade_agent WHERE id = $1",
    )
    .bind(agent)
    .fetch_one(conn)
    .await
}

/// The child an agent asked for, as the person deciding sees it.
pub(crate) struct HeldChild<'a> {
    pub task: i64,
    pub parent: i64,
    pub root: i64,
    pub action: &'a ActionRow,
    pub agent: i64,
    pub args: &'a Map<String, Value>,
    pub prompt: Option<&'a AssignPrompt>,
}

/// Write the `HELD` events of a held child in its creation's transaction: on the child, its
/// parent and (when it is another task) its root. Returns the events, to fan out after commit.
pub(crate) async fn record_held_child(
    tx: &mut Transaction<'_, Postgres>,
    child: &HeldChild<'_>,
) -> Result<Vec<i64>, sqlx::Error> {
    let caller_agent: i64 = sqlx::query_scalar("SELECT agent_id FROM facade_task WHERE id = $1")
        .bind(child.parent)
        .fetch_one(&mut **tx)
        .await?;
    let caller_name = agent_name(tx, caller_agent).await?;
    let target_name = agent_name(tx, child.agent).await?;
    let (caller_action, caller_action_name) = asking_action(tx, child.parent).await?;
    let message = child
        .prompt
        .map(|prompt| prompt.title.clone())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| format!("{caller_name} wants to run {}", child.action.name));
    let value = json!({
        "kind": "assign",
        "prompt": child.prompt,
        "action": {"id": child.action.id.to_string(), "name": child.action.name, "hash": child.action.hash},
        "agent": {"id": child.agent.to_string(), "name": target_name},
        "args": child.args,
        "caller_task": child.parent.to_string(),
        "caller_agent": {"id": caller_agent.to_string(), "name": caller_name},
        "caller_action": {"id": caller_action.to_string(), "name": caller_action_name},
    });
    let event = |value: Value| NewEvent {
        message: Some(message.clone()),
        value: Some(value),
        ..NewEvent::default()
    };
    let mut events =
        vec![insert_event(&mut **tx, child.task, "HELD", &event(value.clone())).await?];
    let mut upstream = value;
    upstream["held"] = json!(child.task.to_string());
    for watcher in watchers(child.parent, child.root) {
        events.push(insert_event(&mut **tx, watcher, "HELD", &event(upstream.clone())).await?);
    }
    Ok(events)
}

/// The action of the task that asks for a child: what an allowance can be bound to.
async fn asking_action(conn: &mut PgConnection, parent: i64) -> Result<(i64, String), sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.name FROM facade_task t JOIN facade_action a ON a.id = t.action_id
          WHERE t.id = $1",
    )
    .bind(parent)
    .fetch_one(conn)
    .await
}

/// What a new child an agent asked for writes in its creation's transaction: the `HELD` events
/// of one that waits, or, for one an allowance lets through, the `DECIDED` that says so.
pub(crate) async fn record_asked_child(
    allowance: Option<Allowance>,
    tx: &mut Transaction<'_, Postgres>,
    child: &HeldChild<'_>,
) -> Result<Vec<i64>, sqlx::Error> {
    match allowance {
        Some(allowance) => record_allowed_child(tx, child, allowance).await,
        None => record_held_child(tx, child).await,
    }
}

/// Write the `DECIDED` of a child an allowance let through: on the child, its parent and (when
/// it is another task) its root, as a person's approval would be. Nothing waited, so it names
/// the action itself.
async fn record_allowed_child(
    tx: &mut Transaction<'_, Postgres>,
    child: &HeldChild<'_>,
    allowance: Allowance,
) -> Result<Vec<i64>, sqlx::Error> {
    let mut value = decision(true, None, true, None);
    value["allowance"] = allowance.value();
    value["action"] = json!({"id": child.action.id.to_string(), "name": child.action.name});
    let event = |value: Value| NewEvent {
        message: Some(format!(
            "{} ran without asking: it is allowed.",
            child.action.name
        )),
        value: Some(value),
        ..NewEvent::default()
    };
    let mut events =
        vec![insert_event(&mut **tx, child.task, "DECIDED", &event(value.clone())).await?];
    let mut upstream = value;
    upstream["held"] = json!(child.task.to_string());
    for watcher in watchers(child.parent, child.root) {
        events.push(insert_event(&mut **tx, watcher, "DECIDED", &event(upstream.clone())).await?);
    }
    Ok(events)
}

/// Who is told about a held child besides itself: its parent, and its root when that is another.
pub(crate) fn watchers(parent: i64, root: i64) -> Vec<i64> {
    if root == parent {
        vec![parent]
    } else {
        vec![parent, root]
    }
}

/// A task's own hold (`HELD` from its agent). Under `AUTO` the server approves it at once.
#[allow(clippy::too_many_arguments)]
pub async fn on_self_hold(
    ctx: &Context,
    agent: i64,
    task: &str,
    message: Option<&str>,
    prompt: Option<&AssignPrompt>,
    details: Option<&Value>,
    blok: Option<&TaskBlok>,
    stamp: crate::persist::positions::Stamp,
) -> PersistResult<()> {
    let Some(row) = crate::persist::reports::agent_task(ctx, agent, task).await? else {
        return Ok(());
    };
    if row.is_done {
        return Ok(());
    }
    let asked = match blok {
        Some(blok) => {
            match crate::task_bloks::shown(ctx, agent, row.id, task_bloks::ASK, blok).await? {
                Some(materialized) => Some(materialized),
                // Refused, and the agent told why: the task is not held.
                None => return Ok(()),
            }
        }
        None => None,
    };
    let message = message
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .or_else(|| prompt.map(|p| p.title.clone()));
    let won = transitions::claim(
        ctx,
        row.id,
        Claim {
            event: Some(NewEvent {
                message,
                value: Some(json!({
                    "kind": "self",
                    "prompt": prompt,
                    "details": details,
                    "blok": asked.map(|id| id.to_string()),
                })),
                ..NewEvent::stamped(stamp)
            }),
            ..Claim::to("HELD")
        },
    )
    .await?;
    if !won {
        if let Some(materialized) = asked {
            let mut conn = ctx.db.acquire().await?;
            task_bloks::discard(&mut conn, materialized).await?;
        }
        return Ok(());
    }
    if asked.is_some() {
        // Only a person answers through a blok.
        return Ok(());
    }
    let policy: String = sqlx::query_scalar("SELECT policy FROM facade_task WHERE id = $1")
        .bind(row.id)
        .fetch_one(&ctx.db)
        .await?;
    if policy != AUTO {
        return Ok(());
    }
    let decided = transitions::claim(
        ctx,
        row.id,
        Claim {
            only_if: Some(&|row: &transitions::TaskRow| row.latest_event_kind == "HELD"),
            event: Some(NewEvent {
                message: Some("Approved by auto-mode.".into()),
                value: Some(decision(true, None, true, None)),
                ..NewEvent::default()
            }),
            ..Claim::to("DECIDED")
        },
    )
    .await?;
    if decided {
        transport::broadcast(
            ctx,
            agent,
            ToAgent::Decide {
                task: row.id.to_string(),
                approved: true,
                answer: None,
                auto: true,
                values: None,
            },
            false,
        )
        .await;
    }
    Ok(())
}

fn decision(approved: bool, answer: Option<&str>, auto: bool, user: Option<&str>) -> Value {
    json!({"approved": approved, "answer": answer, "auto": auto, "user": user})
}

/// What a person answered through a blok, recorded with the decision.
fn decision_with(mut decided: Value, values: Option<&Map<String, Value>>) -> Value {
    if let Some(values) = values {
        decided["values"] = Value::Object(values.clone());
    }
    decided
}

#[derive(Debug, sqlx::FromRow)]
struct HeldRow {
    is_done: bool,
    latest_event_kind: String,
    agent_id: i64,
    parent_id: Option<i64>,
    root_id: Option<i64>,
    organization_id: i64,
    /// The client the task was assigned from: for a child, the agent that asked for it.
    caller_client: Option<i64>,
    /// The task's own agent's client: for a task's own hold, the agent that holds.
    agent_client: i64,
    /// The user the run is for: its root's caller.
    root_user: Option<i64>,
    /// What waits: `assign` (a child never dispatched) or `self` (the task's own hold).
    held_kind: Option<String>,
    /// The materialization a self-hold asks through, if it holds on a blok.
    held_blok: Option<String>,
}

/// A person's answer to a held task (`decide`). Only the user the run is for may decide, and
/// never from the client of the agent that asked or holds: an agent does not approve itself.
pub async fn decide(
    ctx: &Context,
    principal: &CallerContext,
    task: &str,
    approved: bool,
    answer: Option<String>,
    values: Option<Map<String, Value>>,
) -> BackendResult<i64> {
    decide_remembering(ctx, principal, task, approved, answer, values, None).await
}

/// [`decide`], and the approval kept as an allowance (`remember`): the action is on the user's
/// auto list from then on, and what else of the run waits for the same answer is released.
pub async fn decide_remembering(
    ctx: &Context,
    principal: &CallerContext,
    task: &str,
    approved: bool,
    answer: Option<String>,
    values: Option<Map<String, Value>>,
    remember: Option<Remember>,
) -> BackendResult<i64> {
    let task_id = parse_id(task)?;
    let row: Option<HeldRow> = sqlx::query_as(
        "SELECT t.is_done, t.latest_event_kind, t.agent_id, t.parent_id, t.root_id,
                a.organization_id, c.client_id AS caller_client, a.client_id AS agent_client,
                rc.user_id AS root_user,
                (SELECT e.value->>'kind' FROM facade_taskevent e
                  WHERE e.task_id = t.id AND e.kind = 'HELD' ORDER BY e.id DESC LIMIT 1) AS held_kind,
                (SELECT e.value->>'blok' FROM facade_taskevent e
                  WHERE e.task_id = t.id AND e.kind = 'HELD' ORDER BY e.id DESC LIMIT 1) AS held_blok
           FROM facade_task t
           JOIN facade_agent a ON a.id = t.agent_id
           LEFT JOIN facade_caller c ON c.id = t.caller_id
           LEFT JOIN facade_task r ON r.id = COALESCE(t.root_id, t.id)
           LEFT JOIN facade_caller rc ON rc.id = r.caller_id
          WHERE t.id = $1",
    )
    .bind(task_id)
    .fetch_optional(&ctx.db)
    .await?;
    let Some(row) = row else {
        return Err(BackendError::Refused(
            "Task matching query does not exist.".into(),
        ));
    };
    if principal.organization != Some(row.organization_id) {
        return Err(BackendError::Forbidden(format!(
            "Task {task} is not in your organization."
        )));
    }
    if row.is_done {
        return Err(BackendError::Refused("Task is already terminal".into()));
    }
    if row.latest_event_kind != "HELD" {
        return Err(BackendError::Refused(format!(
            "Task {task} is not held ({}): there is nothing to decide.",
            row.latest_event_kind
        )));
    }
    if row.root_user != Some(principal.user) {
        return Err(BackendError::Forbidden(
            "Only the user this run is for may decide what it holds.".into(),
        ));
    }
    if row.held_kind.as_deref() == Some(crate::halfway::KIND) {
        return Err(BackendError::Refused(
            "Its move failed halfway: say where the thing is now (`settleMove`).".into(),
        ));
    }
    let asking_client = match row.held_kind.as_deref() {
        Some("self") => Some(row.agent_client),
        // A task trigger held it: no client asked, its caller decides from anywhere.
        Some("trigger") => None,
        _ => row.caller_client,
    };
    if asking_client == Some(principal.client) {
        return Err(BackendError::Forbidden(
            "An agent may not decide its own hold: a person decides, from another client.".into(),
        ));
    }

    if remember.is_some()
        && (!approved || row.held_kind.as_deref() == Some("self") || row.parent_id.is_none())
    {
        return Err(BackendError::Refused(
            "Only the approval of a call an agent asked for can be remembered.".into(),
        ));
    }

    let values = match (
        row.held_blok.as_deref().and_then(|b| b.parse::<i64>().ok()),
        values,
    ) {
        // An ask is answered through its blok: approving it checks what was answered, nothing
        // included, against the blok's returns.
        (Some(materialized), values) if approved => {
            let values = values.unwrap_or_default();
            let mut conn = ctx.db.acquire().await?;
            let returns = task_bloks::returns_of(&mut conn, materialized).await?;
            validate_assignment_args(&returns, &values).map_err(|e| {
                BackendError::Refused(format!("The answer does not fit the blok's returns: {e}"))
            })?;
            Some(values)
        }
        (_, None) => None,
        (Some(_), Some(_)) => {
            return Err(BackendError::Refused(
                "A dismissed ask carries no values.".into(),
            ))
        }
        (None, Some(_)) => {
            return Err(BackendError::Refused(format!(
                "Task {task} does not ask through a blok: its decision carries no values."
            )))
        }
    };
    let mut decided = decision_with(
        decision(
            approved,
            answer.as_deref(),
            false,
            Some(&principal.user_sub),
        ),
        values.as_ref(),
    );
    if let Some(remember) = remember {
        decided["remember"] = json!(remember.name());
    }
    if row.held_kind.as_deref() == Some("self") {
        decide_self(
            ctx,
            task_id,
            row.agent_id,
            approved,
            answer,
            values,
            decided,
        )
        .await?;
    } else {
        let watchers = row
            .parent_id
            .map(|parent| watchers(parent, row.root_id.unwrap_or(parent)))
            .unwrap_or_default();
        decide_child(ctx, task_id, &watchers, approved, answer, decided, remember).await?;
        if let (Some(_), Some(parent)) = (remember, row.parent_id) {
            release_allowed(ctx, row.root_id.unwrap_or(parent)).await?;
        }
    }
    Ok(task_id)
}

/// Approve what else of a run waits and is covered by an allowance by now: written with a
/// decision, a rule answers the calls that were already asking too.
async fn release_allowed(ctx: &Context, root: i64) -> BackendResult<()> {
    let waiting: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT id, action_id, parent_id FROM facade_task t
          WHERE root_id = $1 AND latest_event_kind = 'HELD' AND is_done = false
            AND dispatch_attempts = 0 AND picked_up_at IS NULL
            AND parent_id IS NOT NULL AND is_higher_order_child = false
            AND NOT EXISTS (SELECT 1 FROM facade_taskevent e WHERE e.task_id = t.id AND e.kind = 'STARTED')
          ORDER BY id",
    )
    .bind(root)
    .fetch_all(&ctx.db)
    .await?;
    for (task, action, parent) in waiting {
        let Some(allowance) = allowance_for(&ctx.db, root, action, parent).await? else {
            continue;
        };
        let mut decided = decision(true, None, true, None);
        decided["allowance"] = allowance.value();
        match decide_child(
            ctx,
            task,
            &watchers(parent, root),
            true,
            None,
            decided,
            None,
        )
        .await
        {
            // Someone decided it in the meantime: theirs stands.
            Ok(()) | Err(BackendError::Refused(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// The answer to a task's own hold: `DECIDED`, and the `DECIDE` its agent waits for.
async fn decide_self(
    ctx: &Context,
    task: i64,
    agent: i64,
    approved: bool,
    answer: Option<String>,
    values: Option<Map<String, Value>>,
    decided: Value,
) -> BackendResult<()> {
    let won = transitions::claim(
        ctx,
        task,
        Claim {
            only_if: Some(&|row: &transitions::TaskRow| row.latest_event_kind == "HELD"),
            event: Some(NewEvent {
                message: Some(if approved { "Approved." } else { "Denied." }.into()),
                value: Some(decided),
                ..NewEvent::default()
            }),
            ..Claim::to("DECIDED")
        },
    )
    .await?;
    if !won {
        return Err(BackendError::Refused(
            "The task is no longer held: someone decided it first.".into(),
        ));
    }
    transport::broadcast(
        ctx,
        agent,
        ToAgent::Decide {
            task: task.to_string(),
            approved,
            answer,
            auto: false,
            values,
        },
        false,
    )
    .await;
    Ok(())
}

/// The task an approved child's Assign goes to: the child itself, or, for a higher-order
/// wrapper (which is never sent anywhere), the lower child that runs it.
async fn runner_of(conn: &mut PgConnection, task: i64) -> Result<i64, sqlx::Error> {
    let lower: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_task WHERE parent_id = $1 AND is_higher_order_child AND NOT is_done ORDER BY id LIMIT 1",
    )
    .bind(task)
    .fetch_optional(conn)
    .await?;
    Ok(lower.unwrap_or(task))
}

/// Let a task held for what was missing run, now nothing is (RFC-2): an automatic approval.
pub async fn release_met(ctx: &Context, task: i64) -> BackendResult<()> {
    release(ctx, task, "Nothing is missing any more.", None).await
}

/// `principal` took the held move over: it is theirs now, and needs nobody's approval.
pub async fn taken_over(ctx: &Context, principal: &CallerContext, task: i64) -> BackendResult<()> {
    release(ctx, task, "Done by hand.", Some(&principal.user_sub)).await
}

async fn release(ctx: &Context, task: i64, why: &str, user: Option<&str>) -> BackendResult<()> {
    let (parent, root): (Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT parent_id, root_id FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await?;
    let watchers = parent
        .map(|parent| watchers(parent, root.unwrap_or(parent)))
        .unwrap_or_default();
    decide_child(
        ctx,
        task,
        &watchers,
        true,
        Some(why.into()),
        decision(true, Some(why), user.is_none(), user),
        None,
    )
    .await
}

/// The answer to a held child: approved, it is dispatched as any assign is; denied, it ends
/// `DENIED`, never having run. Its parent and root get the `DECIDED` too. `remember` writes the
/// allowance in the same transaction as the approval.
async fn decide_child(
    ctx: &Context,
    task: i64,
    watchers: &[i64],
    approved: bool,
    answer: Option<String>,
    decided: Value,
    remember: Option<Remember>,
) -> BackendResult<()> {
    // Approved, a carry still needs its route: without it, it goes on waiting for that.
    let unmet = if approved {
        crate::carry::ready(&ctx.db, task).await?
    } else {
        None
    };
    let mut tx = ctx.db.begin().await?;
    let kind: Option<(String, bool, Option<chrono::DateTime<Utc>>)> = sqlx::query_as(
        "SELECT latest_event_kind, is_done, not_before FROM facade_task WHERE id = $1 FOR UPDATE",
    )
    .bind(task)
    .fetch_optional(&mut *tx)
    .await?;
    // A scheduled task held before it is due: approving it lifts the hold, it runs when due.
    let early = approved
        && (unmet.is_some()
            || kind
                .as_ref()
                .and_then(|(_, _, due)| *due)
                .is_some_and(|due| due > Utc::now()));
    if !matches!(&kind, Some((kind, false, _)) if kind == "HELD") {
        return Err(BackendError::Refused(
            "The task is no longer held: someone decided it first.".into(),
        ));
    }
    if let Some(remember) = remember {
        remember_allowance(&mut tx, task, remember).await?;
    }
    let runner = runner_of(&mut tx, task).await?;
    let message = match (approved, decided["auto"] == json!(true)) {
        (true, true) => "Allowed without asking.",
        (true, false) => "Approved.",
        (false, _) => "Denied.",
    };
    let decided_event = NewEvent {
        message: Some(message.into()),
        value: Some(decided.clone()),
        ..NewEvent::default()
    };
    let mut events = vec![insert_event(&mut *tx, task, "DECIDED", &decided_event).await?];
    let mut upstream = decided.clone();
    upstream["held"] = json!(task.to_string());
    for &watcher in watchers {
        let event = NewEvent {
            value: Some(upstream.clone()),
            ..decided_event.clone()
        };
        events.push(insert_event(&mut *tx, watcher, "DECIDED", &event).await?);
    }

    let mut saved = vec![task];
    if early {
        update_task_kind(&mut tx, task, "QUEUED", false).await?;
        let mut message = "Approved: it runs when due.".to_owned();
        if let Some(unmet) = &unmet {
            // Due now: the sweep holds it with what is missing, and lets it go once nothing is.
            sqlx::query(
                "UPDATE facade_task SET not_before = COALESCE(not_before, now()) WHERE id = $1",
            )
            .bind(task)
            .execute(&mut *tx)
            .await?;
            message = format!("Approved: it runs when it can. {unmet}");
        }
        events.push(
            insert_event(
                &mut *tx,
                task,
                "LOG",
                &NewEvent::default().with_message(Some(message)),
            )
            .await?,
        );
    } else if approved {
        // From here on it is an ordinary dispatched task: the pickup watchdog's clock starts now.
        for target in dict_of(task, runner) {
            update_task_kind(&mut tx, target, "QUEUED", false).await?;
        }
        sqlx::query(
            "UPDATE facade_task SET dispatched_at = $2, dispatch_attempts = 1 WHERE id = $1",
        )
        .bind(runner)
        .bind(Utc::now())
        .execute(&mut *tx)
        .await?;
        events.push(
            insert_event(
                &mut *tx,
                task,
                "QUEUED",
                &NewEvent::default().with_message(Some("Approved: handed to its agent.".into())),
            )
            .await?,
        );
        if runner != task {
            saved.push(runner);
        }
    } else {
        let denied = NewEvent {
            message: Some("Denied: it never ran.".into()),
            value: Some(json!({"answer": answer, "user": decided["user"]})),
            ..NewEvent::default()
        };
        for target in dict_of(task, runner) {
            update_task_kind(&mut tx, target, "DENIED", true).await?;
            if target != task {
                saved.push(target);
            }
        }
        events.push(insert_event(&mut *tx, task, "DENIED", &denied).await?);
    }
    // Handed over in the transaction that approves it. (What the assign is built from, the
    // approval does not change.)
    let mut handover = None;
    if approved && !early {
        let agent: i64 = sqlx::query_scalar("SELECT agent_id FROM facade_task WHERE id = $1")
            .bind(runner)
            .fetch_one(&mut *tx)
            .await?;
        if let Some(mut assign) = build_redispatch_assign(ctx, runner).await? {
            assign.message = answer;
            handover = Some((
                agent,
                crate::transport::hand_over(&mut tx, agent, assign).await?,
            ));
        }
    }
    tx.commit().await?;
    for target in saved {
        signals::task_saved(ctx, target, false).await;
    }
    for event in events {
        signals::task_event_created(ctx, event).await;
    }

    if approved && !early {
        match handover {
            Some((agent, handover)) => {
                crate::backend::handed_over(ctx, runner, agent, handover).await
            }
            None => {
                transitions::finalize_terminal(
                    ctx,
                    runner,
                    "CRITICAL",
                    "Approved, but the Assign could not be built (no caller identity, or the provenance policy refused).",
                    None,
                    transitions::Guard {
                        only_if: None,
                        extra: None,
                        skip_locked: false,
                    },
                )
                .await?;
            }
        }
    }
    Ok(())
}

/// The held task and, for a wrapper, its lower child: both move together.
fn dict_of(task: i64, runner: i64) -> Vec<i64> {
    if runner == task {
        vec![task]
    } else {
        vec![task, runner]
    }
}

/// Settle a held child that is cancelled or interrupted before anyone decided: no agent has
/// it, so nobody confirms. Its lower child, when it is a higher-order wrapper, goes with it.
pub async fn settle_held_lower(
    tx: &mut Transaction<'_, Postgres>,
    task: i64,
    outcome: &str,
) -> Result<Option<i64>, sqlx::Error> {
    let runner = runner_of(tx, task).await?;
    if runner == task {
        return Ok(None);
    }
    update_task_kind(tx, runner, outcome, true).await?;
    Ok(Some(runner))
}

/// End the children of a task that ended while they were still held: nobody decided, no agent
/// ever had them, so they end `CANCELLED` with it and their caller is told. Called whenever a
/// task ends (`transitions::claim`), so a held child never outlives its parent.
pub async fn settle_held_children(ctx: &Context, parent: i64) -> Result<(), sqlx::Error> {
    let mut tx = ctx.db.begin().await?;
    let held: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_task
          WHERE parent_id = $1 AND latest_event_kind = 'HELD' AND is_done = false
            AND dispatch_attempts = 0 AND picked_up_at IS NULL
          ORDER BY id FOR UPDATE SKIP LOCKED",
    )
    .bind(parent)
    .fetch_all(&mut *tx)
    .await?;
    if held.is_empty() {
        return Ok(());
    }
    let mut saved = vec![];
    let mut events = vec![];
    for task in held {
        update_task_kind(&mut tx, task, "CANCELLED", true).await?;
        events.push(
            insert_event(
                &mut *tx,
                task,
                "CANCELLED",
                &NewEvent::default()
                    .with_message(Some("Its parent ended while it was held.".into())),
            )
            .await?,
        );
        saved.push(task);
        if let Some(lower) = settle_held_lower(&mut tx, task, "CANCELLED").await? {
            saved.push(lower);
        }
    }
    tx.commit().await?;
    for task in saved {
        signals::task_saved(ctx, task, false).await;
    }
    for event in events {
        signals::task_event_created(ctx, event).await;
    }
    Ok(())
}
