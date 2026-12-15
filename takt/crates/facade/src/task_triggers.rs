//! Task triggers: what a signal does to one task (RFC-1, part 4; `facade/models/task_trigger.py`).
//!
//! A task trigger changes only its own task: it holds or reassigns a scheduled one, cancels one,
//! or interrupts or pauses a running one. It matches a signal of its kind and structure whose
//! object is the task's argument `about` (also nested in a list or model), or, with `about` =
//! `resource`, a thing the task books; and whose descriptors meet its conditions. A signal the
//! task itself (or a run below it) caused is not matched. A reaction that does not fit the
//! task's state is skipped. Either way the task's log says so.
//!
//! Signals are best-effort: a missed one is a missed reaction, nothing retries it.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::{self, BackendError, BackendResult, Control};
use crate::context::Context;
use crate::persist::transitions::{insert_event, NewEvent};
use crate::signals;

/// A trigger given with the assign (`TaskTriggerInputModel`); this server compiled its conditions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskTriggerInput {
    pub kind: String,
    pub identifier: String,
    pub about: String,
    #[serde(default)]
    pub conditions: Option<Value>,
    pub reaction: String,
    #[serde(default)]
    pub compiled_jsonpath: Option<String>,
}

const KINDS: [&str; 3] = ["CREATED", "UPDATED", "DELETED"];
const REACTIONS: [&str; 5] = [
    "HOLD",
    "REASSIGN_IF_POSSIBLE",
    "CANCEL",
    "INTERRUPT",
    "PAUSE",
];

/// Refused unless every trigger names a signal kind, a reaction, and `resource` or an argument.
pub fn checked(triggers: &[TaskTriggerInput], args: &[String]) -> BackendResult<()> {
    for trigger in triggers {
        if !KINDS.contains(&trigger.kind.as_str()) {
            return Err(BackendError::Refused(format!(
                "A task trigger reacts to CREATED, UPDATED or DELETED, not {:?}.",
                trigger.kind
            )));
        }
        if !REACTIONS.contains(&trigger.reaction.as_str()) {
            return Err(BackendError::Refused(format!(
                "A task trigger does one of {REACTIONS:?}, not {:?}.",
                trigger.reaction
            )));
        }
        if trigger.about != "resource" && !args.contains(&trigger.about) {
            return Err(BackendError::Refused(format!(
                "A task trigger is about `resource` or one of the action's arguments, not {:?}.",
                trigger.about
            )));
        }
    }
    Ok(())
}

/// Write the assign's triggers, in its transaction.
pub async fn insert(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    caller: i64,
    triggers: &[TaskTriggerInput],
) -> Result<(), sqlx::Error> {
    for trigger in triggers {
        sqlx::query(
            "INSERT INTO facade_tasktrigger
                (task_id, kind, identifier, about, conditions, compiled_jsonpath, reaction,
                 created_by_id, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())",
        )
        .bind(task)
        .bind(&trigger.kind)
        .bind(&trigger.identifier)
        .bind(&trigger.about)
        .bind(sqlx::types::Json(
            trigger.conditions.clone().unwrap_or_else(|| json!([])),
        ))
        .bind(&trigger.compiled_jsonpath)
        .bind(&trigger.reaction)
        .bind(caller)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// A signal's facts a task trigger matches on.
pub struct Signalled<'a> {
    pub id: i64,
    pub kind: &'a str,
    pub identifier: &'a str,
    pub object: &'a str,
    pub descriptors: &'a Value,
    pub organization: i64,
    pub causing_task: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Matched {
    id: i64,
    task_id: i64,
    reaction: String,
    created_by_id: Option<i64>,
}

/// Every task trigger `signal` matches, oldest first.
async fn matching(
    conn: &mut sqlx::PgConnection,
    signal: &Signalled<'_>,
) -> Result<Vec<Matched>, sqlx::Error> {
    sqlx::query_as(
        "SELECT tt.id, tt.task_id, tt.reaction, tt.created_by_id
           FROM facade_tasktrigger tt
           JOIN facade_task t ON t.id = tt.task_id
           JOIN facade_agent a ON a.id = t.agent_id
          WHERE tt.kind = $1 AND tt.identifier = $2 AND a.organization_id = $3 AND NOT t.is_done
            AND (tt.compiled_jsonpath IS NULL
                 OR jsonb_path_match($4::jsonb, tt.compiled_jsonpath::jsonpath, '{}'::jsonb, true) IS TRUE)
            AND CASE WHEN tt.about = 'resource' THEN EXISTS (
                         SELECT 1 FROM facade_booking b
                          WHERE b.task_id = t.id AND b.identifier = $2 AND b.object = $5)
                     ELSE jsonb_path_exists(
                         t.args -> tt.about,
                         'lax $.** ? (@.\"__identifier\" == $i && @.object == $o)',
                         jsonb_build_object('i', $2::text, 'o', $5::text), true) IS TRUE
                END
            AND NOT EXISTS (
                SELECT 1 FROM facade_task c
                 WHERE c.id = $6 AND (c.id = t.id OR c.root_id = t.id OR c.parent_id = t.id))
          ORDER BY tt.id",
    )
    .bind(signal.kind)
    .bind(signal.identifier)
    .bind(signal.organization)
    .bind(signal.descriptors)
    .bind(signal.object)
    .bind(signal.causing_task)
    .fetch_all(conn)
    .await
}

/// Do what `trigger` says to its task; what became of it, for the task's log.
async fn react(ctx: &Context, trigger: &Matched, signal: &Signalled<'_>) -> BackendResult<String> {
    let cause = json!({
        "trigger": trigger.id.to_string(),
        "signal": signal.id.to_string(),
        "about": {"identifier": signal.identifier, "object": signal.object, "kind": signal.kind},
    });
    let task = trigger.task_id;
    // INTERRUPT and PAUSE reach a task an agent has; a waiting one has none.
    if matches!(trigger.reaction.as_str(), "INTERRUPT" | "PAUSE") {
        let dispatched: bool = sqlx::query_scalar(
            "SELECT dispatch_attempts > 0 OR picked_up_at IS NOT NULL FROM facade_task WHERE id = $1",
        )
        .bind(task)
        .fetch_one(&ctx.db)
        .await?;
        if !dispatched {
            return Err(BackendError::Refused(
                "it has not been handed to its agent yet (hold or cancel a waiting task)".into(),
            ));
        }
    }
    let control = |control| async move {
        backend::request_control(ctx, &task.to_string(), control, trigger.created_by_id).await
    };
    Ok(match trigger.reaction.as_str() {
        "HOLD" => {
            let message = format!(
                "Held: {} {}:{} was {}.",
                if signal.kind == "DELETED" {
                    "the thing"
                } else {
                    "its"
                },
                signal.identifier,
                signal.object,
                signal.kind.to_lowercase()
            );
            if crate::scheduling::hold(ctx, task, cause, message).await? {
                "held".into()
            } else {
                "already held".into()
            }
        }
        "REASSIGN_IF_POSSIBLE" => {
            match crate::scheduling::reassign_if_possible(ctx, task, cause).await? {
                Some(agent) => format!("reassigned to agent {agent}"),
                None => "no other agent can take it: left as it is".into(),
            }
        }
        "CANCEL" => {
            control(Control::Cancel).await?;
            "cancelled".into()
        }
        "INTERRUPT" => {
            control(Control::Interrupt).await?;
            "interrupted".into()
        }
        "PAUSE" => {
            control(Control::Pause).await?;
            "paused".into()
        }
        other => return Err(BackendError::Refused(format!("Unknown reaction {other:?}"))),
    })
}

/// React to `signal` with every task trigger it matches; how many changed their task.
///
/// Matched on `conn` (the sweep's transaction); reacted and logged outside it: a row it wrote
/// for a task would block the reaction's own lock on that task.
pub async fn fire(
    ctx: &Context,
    conn: &mut sqlx::PgConnection,
    signal: &Signalled<'_>,
) -> Result<usize, sqlx::Error> {
    let mut changed = 0;
    for trigger in matching(conn, signal).await? {
        // A signal swept again (its sweep failed after reacting) is not reacted to twice.
        let done: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM facade_taskevent
                             WHERE task_id = $1 AND kind = 'LOG' AND value @> $2::jsonb)",
        )
        .bind(trigger.task_id)
        .bind(json!({"taskTrigger": trigger.id.to_string(), "signal": signal.id.to_string()}))
        .fetch_one(&ctx.db)
        .await?;
        if done {
            continue;
        }
        let (message, acted) = match react(ctx, &trigger, signal).await {
            Ok(done) => (
                format!(
                    "Task trigger {} ({}): {done}.",
                    trigger.id, trigger.reaction
                ),
                true,
            ),
            Err(error) => (
                format!(
                    "Task trigger {} ({}) skipped: {error}",
                    trigger.id, trigger.reaction
                ),
                false,
            ),
        };
        let event = insert_event(
            &ctx.db,
            trigger.task_id,
            "LOG",
            &NewEvent {
                message: Some(message),
                value: Some(json!({
                    "taskTrigger": trigger.id.to_string(),
                    "signal": signal.id.to_string(),
                    "acted": acted,
                })),
                ..NewEvent::default()
            },
        )
        .await?;
        if acted {
            changed += 1;
            sqlx::query("UPDATE facade_tasktrigger SET last_fired_at = now() WHERE id = $1")
                .bind(trigger.id)
                .execute(&ctx.db)
                .await?;
        }
        signals::task_event_created(ctx, event).await;
    }
    Ok(changed)
}
