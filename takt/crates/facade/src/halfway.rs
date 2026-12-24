//! A move that failed halfway (RFC-2): nobody knows where the thing is, so the run does not fail
//! with it but asks a person. The carry is `HELD` (`{"kind": "move", ...}` on it, its parent and
//! root), and no agent's any more, until somebody says ([`settle`]):
//!
//! - `THERE`: they put it in the target. The carry is completed.
//! - `AGAIN`: they put it back in the source. The robot gets the move as a new task, a child of
//!   the carry that ends for it (an agent never runs one task twice), and may fail halfway too.
//! - `GIVE_UP`: the carry fails as it did.

use serde_json::{json, Value};

use crate::backend::{coordinates, BackendError, BackendResult};
use crate::caller_context::CallerContext;
use crate::carry;
use crate::context::Context;
use crate::holds::watchers;
use crate::locks::{self, Want};
use crate::persist::reconcile::build_redispatch_assign;
use crate::persist::transitions::{self, insert_event, update_task_kind, Claim, NewEvent, TaskRow};
use crate::persist::{run_after, After};
use crate::place_requires::{name_of, Found};
use crate::routes::{bind_between, mover_not_ready};
use crate::things::{put_in_slot, unsure_in};
use crate::{holds, signals};

/// The `kind` of such a hold.
pub const KIND: &str = "move";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    There,
    Again,
    GiveUp,
}

impl Outcome {
    pub fn parse(given: &str) -> BackendResult<Self> {
        match given {
            "THERE" => Ok(Self::There),
            "AGAIN" => Ok(Self::Again),
            "GIVE_UP" => Ok(Self::GiveUp),
            other => Err(BackendError::Refused(format!(
                "Unknown outcome {other:?}: it is THERE, AGAIN or GIVE_UP."
            ))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::There => "THERE",
            Self::Again => "AGAIN",
            Self::GiveUp => "GIVE_UP",
        }
    }
}

/// Whether `row` is an open task that is no agent's: one a person is asked about, or one its
/// repeat runs for. What its agent still says of it is of the past.
pub fn nobodys(row: &TaskRow) -> bool {
    !row.is_done
        && row.picked_up_at.is_none()
        && row.dispatch_attempts == 0
        && matches!(row.latest_event_kind.as_str(), "HELD" | "DECIDED")
}

#[derive(sqlx::FromRow)]
struct Carry {
    agent_id: i64,
    agent: String,
    args: Value,
    ports: Value,
    /// Whether it returns nothing, so that a person can do it in its place.
    silent: bool,
    parent_id: i64,
    root_id: Option<i64>,
}

async fn slot(conn: &mut sqlx::PgConnection, id: i64) -> Result<Option<Found>, sqlx::Error> {
    let row: Option<(String, i64, String)> = sqlx::query_as(
        "SELECT s.name, s.agent_id, a.name FROM facade_slot s JOIN facade_agent a ON a.id = s.agent_id
          WHERE s.id = $1",
    )
    .bind(id)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|(slot, owner, owner_name)| Found {
        id,
        name: format!("{owner_name}.{slot}"),
        slot,
        owner,
    }))
}

/// `task`, a robot's, failed (`kind`, as `report` says), or `repeat` did for it: ask a person if
/// that left the one thing it moved somewhere on the way. `false` when it simply failed: nothing
/// had moved, it was told to stop, or the workflow is over.
pub async fn ask(
    ctx: &Context,
    task: i64,
    kind: &str,
    report: NewEvent,
    repeat: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let mut tx = ctx.db.begin().await?;
    let row: Option<Carry> = sqlx::query_as(
        "SELECT t.agent_id, a.name AS agent, t.args, ac.args AS ports, t.parent_id, t.root_id,
                COALESCE(NULLIF(ac.returns, 'null'), '[]') = '[]' AS silent
           FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id
           JOIN facade_agent a ON a.id = t.agent_id JOIN facade_task p ON p.id = t.parent_id
          WHERE t.id = $1 AND NOT t.is_done AND NOT p.is_done AND a.kind <> 'HUMAN'
            AND ac.args @> '[{\"identifier\": \"@rekuest/trajectory\"}]'
            AND NOT EXISTS (SELECT 1 FROM facade_task s
                             WHERE s.id IN (t.id, t.parent_id, t.root_id, $2)
                               AND s.latest_instruct_kind IN ('CANCEL', 'INTERRUPT'))
            FOR UPDATE OF t",
    )
    .bind(task)
    .bind(repeat)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else { return Ok(false) };
    let Some(way) = carry::way(&row.ports, &row.args) else {
        return Ok(false);
    };
    match repeat {
        // Its own end was followed already: the thing is unsure by it.
        Some(repeat) => {
            let unsure: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM facade_placement
                                 WHERE agent_id = $1 AND state = 'UNSURE' AND state_task_id = $2)",
            )
            .bind(way.thing)
            .bind(repeat)
            .fetch_one(&mut *tx)
            .await?;
            if !unsure {
                return Ok(false);
            }
        }
        None => {
            let left = carry::left(&mut tx, task, true).await?;
            if !left.iter().any(|(thing, ..)| *thing == way.thing) {
                return Ok(false);
            }
            for (thing, ..) in left {
                unsure_in(&mut tx, thing, task).await?;
            }
        }
    }
    let (Some(source), Some(target)) = (
        slot(&mut tx, way.source).await?,
        slot(&mut tx, way.target).await?,
    ) else {
        return Ok(false); // a slot it goes between is gone: nothing to go on to
    };
    let thing: String = sqlx::query_scalar("SELECT name FROM facade_agent WHERE id = $1")
        .bind(way.thing)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE facade_task
            SET latest_event_kind = 'HELD', dispatch_attempts = 0, picked_up_at = NULL,
                dispatched_at = NULL, not_before = NULL, interrupt_at = NULL, waiting_for = NULL,
                revision = revision + 1, updated_at = now()
          WHERE id = $1",
    )
    .bind(task)
    .execute(&mut *tx)
    .await?;
    let named = |id: i64, name: &str| json!({"id": id.to_string(), "name": name});
    let value = json!({
        "kind": KIND,
        "thing": named(way.thing, &thing),
        "source": named(source.id, &source.name),
        "target": named(target.id, &target.name),
        "agent": named(row.agent_id, &row.agent),
        "failed": kind,
        "error": report.message,
        "by_hand": row.silent,
    });
    let held = NewEvent {
        message: Some(format!(
            "{} stopped on the way from {} to {}. Where is {thing} now?",
            row.agent, source.name, target.name
        )),
        ..report
    };
    let mut events = vec![
        insert_event(
            &mut *tx,
            task,
            "HELD",
            &NewEvent {
                value: Some(value.clone()),
                ..held.clone()
            },
        )
        .await?,
    ];
    let told = NewEvent::default().with_message(held.message.clone());
    events.extend(tell(&mut tx, &row, task, "HELD", told, value).await?);
    tx.commit().await?;
    run_after(
        ctx,
        vec![After::AgentSaved(way.thing), After::TaskSaved(task)],
    )
    .await;
    for event in events {
        signals::task_event_created(ctx, event).await;
    }
    // The robot is through with it: its locks go, the run keeps its own.
    locks::settle(ctx).await?;
    Ok(true)
}

/// Write `event` on who follows the run, naming the carry (`held`).
async fn tell(
    conn: &mut sqlx::PgConnection,
    row: &Carry,
    task: i64,
    kind: &str,
    event: NewEvent,
    mut value: Value,
) -> Result<Vec<i64>, sqlx::Error> {
    value["held"] = json!(task.to_string());
    let event = NewEvent {
        value: Some(value),
        ..event
    };
    let mut events = vec![];
    for watcher in watchers(row.parent_id, row.root_id.unwrap_or(row.parent_id)) {
        events.push(insert_event(&mut *conn, watcher, kind, &event).await?);
    }
    Ok(events)
}

#[derive(sqlx::FromRow)]
struct Asked {
    #[sqlx(flatten)]
    carry: Carry,
    organization: i64,
    /// The client the workflow called from, and the robot's: neither answers for a person.
    caller_client: Option<i64>,
    agent_client: i64,
    root_user: Option<i64>,
    held: Option<Value>,
}

/// `principal` says where the thing of the failed move `task` is now, and so how it goes on.
/// For the user whose run it is, and coordinators.
pub async fn settle(
    ctx: &Context,
    principal: &CallerContext,
    task: i64,
    outcome: Outcome,
) -> BackendResult<i64> {
    let refuse = |why: String| Err(BackendError::Refused(why));
    let asked: Option<Asked> = sqlx::query_as(
        "SELECT t.agent_id, a.name AS agent, t.args, ac.args AS ports, t.parent_id, t.root_id,
                COALESCE(NULLIF(ac.returns, 'null'), '[]') = '[]' AS silent,
                a.organization_id AS organization, c.client_id AS caller_client, a.client_id AS agent_client,
                rc.user_id AS root_user,
                (SELECT e.value FROM facade_taskevent e
                  WHERE e.task_id = t.id AND e.kind = 'HELD' ORDER BY e.id DESC LIMIT 1) AS held
           FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id
           JOIN facade_agent a ON a.id = t.agent_id
           LEFT JOIN facade_caller c ON c.id = t.caller_id
           LEFT JOIN facade_task r ON r.id = COALESCE(t.root_id, t.id)
           LEFT JOIN facade_caller rc ON rc.id = r.caller_id
          WHERE t.id = $1 AND t.parent_id IS NOT NULL
            AND NOT t.is_done AND t.latest_event_kind = 'HELD'",
    )
    .bind(task)
    .fetch_optional(&ctx.db)
    .await?;
    let found = asked
        .filter(|a| principal.organization == Some(a.organization))
        .and_then(|a| {
            let held = a.held.clone().filter(|held| held["kind"] == KIND)?;
            let way = carry::way(&a.carry.ports, &a.carry.args)?;
            Some((a, held, way))
        });
    let Some((asked, held, way)) = found else {
        return refuse(format!("Task {task} is no move that failed halfway."));
    };
    if asked.root_user != Some(principal.user) && !coordinates(principal) {
        return Err(BackendError::Forbidden(
            "Only the user this run is for, or a coordinator, may say where it is.".into(),
        ));
    }
    if asked.caller_client == Some(principal.client) || asked.agent_client == principal.client {
        return Err(BackendError::Forbidden(
            "An agent may not say it of its own move or call: a person does, from another client."
                .into(),
        ));
    }
    let row = asked.carry;
    if outcome == Outcome::There && !row.silent {
        return refuse(format!(
            "{} returns something, which nobody can in its place: let it try again, or give up.",
            row.agent
        ));
    }

    let mut conn = ctx.db.acquire().await?;
    let (Some(source), Some(target)) = (
        slot(&mut conn, way.source).await?,
        slot(&mut conn, way.target).await?,
    ) else {
        return refuse("A slot of its route is gone: give up.".into());
    };
    drop(conn);
    let put = match outcome {
        Outcome::There => Some(&target),
        Outcome::Again => Some(&source),
        Outcome::GiveUp => None,
    };
    if let Some(put) = put {
        let wants = [
            Want::moving(way.thing, None),
            Want::slot(put.owner, &put.slot),
        ];
        if let Some(why) = locks::held_by_others(&ctx.db, task, &wants).await? {
            return refuse(why);
        }
        let mut conn = ctx.db.acquire().await?;
        if let Some(why) = locks::taken(&mut conn, put.owner, &put.slot, &[way.thing]).await? {
            return refuse(why);
        }
    }
    // Taught anew since, or by now not to be used.
    let handle = match outcome {
        Outcome::Again => {
            match bind_between(&ctx.db, row.agent_id, source.clone(), target.clone()).await? {
                Ok(bound) => match mover_not_ready(&ctx.db, &bound).await? {
                    None => Some(bound.handle),
                    Some(why) => return refuse(why),
                },
                Err(why) => return refuse(why),
            }
        }
        _ => None,
    };
    let thing = name_of(&ctx.db, way.thing).await?;

    let mut tx = ctx.db.begin().await?;
    let still: Option<bool> = sqlx::query_scalar(
        "SELECT latest_event_kind = 'HELD' AND NOT is_done AND dispatch_attempts = 0
           FROM facade_task WHERE id = $1 FOR UPDATE",
    )
    .bind(task)
    .fetch_optional(&mut *tx)
    .await?;
    if still != Some(true) {
        return refuse("Somebody said it first.".into());
    }
    if let Some(put) = put {
        if let Err(why) = put_in_slot(&mut tx, way.thing, put.id, Some(task)).await? {
            return refuse(why);
        }
    }
    let said = match put {
        Some(put) => format!("{thing} is in {} now.", put.name),
        None => "Given up.".to_owned(),
    };
    let value = json!({
        "approved": outcome != Outcome::GiveUp,
        "answer": said,
        "auto": false,
        "user": principal.user_sub,
        "move": outcome.name(),
    });
    let decided = NewEvent::default().with_message(Some(said.clone()));
    let mut events = vec![
        insert_event(
            &mut *tx,
            task,
            "DECIDED",
            &NewEvent {
                value: Some(value.clone()),
                ..decided.clone()
            },
        )
        .await?,
    ];
    events.extend(tell(&mut tx, &row, task, "DECIDED", decided, value).await?);
    let end = match outcome {
        Outcome::There => Some(("COMPLETED", format!("{said} Done by hand."))),
        Outcome::GiveUp => Some((
            // As its agent said it.
            if held["failed"] == "CRITICAL" {
                "CRITICAL"
            } else {
                "FAILED"
            },
            held["error"].as_str().unwrap_or(&said).to_owned(),
        )),
        Outcome::Again => None,
    };
    let mut repeat = None;
    match end {
        Some((kind, message)) => {
            let claim = Claim {
                mark_done: true,
                by_agent: true,
                event: Some(NewEvent::default().with_message(Some(message))),
                ..Claim::to(kind)
            };
            events.extend(
                transitions::claim_in(&mut tx, task, &claim)
                    .await?
                    .flatten(),
            );
        }
        None => {
            let mut args = row.args.clone();
            args[&way.route]["handle"] = json!(handle);
            update_task_kind(&mut tx, task, "DECIDED", false).await?;
            repeat = Some(send(&mut tx, task, &args).await?);
        }
    }
    tx.commit().await?;

    let mut after = vec![After::TaskSaved(task)];
    if put.is_some() {
        after.push(After::AgentSaved(way.thing));
    }
    after.extend(events.into_iter().map(After::Event));
    run_after(ctx, after).await;
    if let Some(repeat) = repeat {
        signals::task_saved(ctx, repeat, true).await;
        match build_redispatch_assign(ctx, repeat).await? {
            Some(assign) => {
                crate::backend::dispatch(ctx, repeat, row.agent_id, assign).await;
            }
            None => {
                transitions::finalize_terminal(
                    ctx,
                    repeat,
                    "CRITICAL",
                    "Its Assign could not be built (no caller identity, or the provenance policy refused).",
                    None,
                    transitions::Guard::default(),
                )
                .await?;
            }
        }
    } else {
        holds::settle_held_children(ctx, task).await?;
        locks::settle(ctx).await?;
    }
    // Who waited for the thing, or for its place, goes on.
    locks::look_again(ctx).await?;
    Ok(task)
}

/// The carry `task` once more, with these args, as its child.
async fn send(conn: &mut sqlx::PgConnection, task: i64, args: &Value) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO facade_task
                (action_id, args, args_hash, reference, parent_id, root_id, agent_id, acted_on,
                 capture, step, implementation_id, code_hash, is_higher_order_child,
                 latest_event_kind, latest_instruct_kind, dependencies, caller_id, dispatched_at,
                 dispatch_attempts, ephemeral, trigger_depth, revision, policy, state_requires,
                 space_id, on_lost, max_resumes, traceparent, duration_seconds, duration_explicit)
         SELECT action_id, $2, args_hash, $3, id, COALESCE(root_id, id), agent_id, acted_on,
                capture, step, implementation_id, code_hash, true,
                'QUEUED', 'ASSIGN', dependencies, caller_id, now(),
                1, ephemeral, trigger_depth, 1, policy, state_requires,
                space_id, on_lost, max_resumes, traceparent, duration_seconds, duration_explicit
           FROM facade_task WHERE id = $1
         RETURNING id",
    )
    .bind(task)
    .bind(args)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(conn)
    .await
}
