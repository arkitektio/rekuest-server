//! A person takes a held move over (RFC-2, "Do it myself"): the one carry that waits, or the
//! dependency for the rest of the run. What was planned stays as it was frozen on the run
//! (`dependencies`); who stepped in is beside it (`taken_over`), and read first when a child is
//! called or a route's mover is named.

use std::collections::HashMap;

use serde_json::{json, Map, Value};
use sqlx::types::Json;
use sqlx::PgPool;

use crate::backend::{coordinates, target, with_names, BackendError, BackendResult, Target};
use crate::caller_context::CallerContext;
use crate::context::Context;
use crate::human::{implementations_for, manual_refusal};
use crate::mutations::agent::add_implementations;
use crate::persist::transitions::{insert_event, NewEvent};
use crate::place_requires::Names;
use crate::signals;

/// The agent that took `dependency` of a run over, read off its `taken_over`.
pub fn agent_for(taken_over: &Value, dependency: &str) -> Option<i64> {
    taken_over
        .get(dependency)?
        .get("agent")?
        .as_str()?
        .parse()
        .ok()
}

/// What `method` of a dependency with these demands is called on a person's agent.
fn interface_for(action_demands: &Value, method: &str) -> Result<String, String> {
    let at = action_demands
        .as_array()
        .into_iter()
        .flatten()
        .position(|slot| slot.get("key").and_then(Value::as_str) == Some(method))
        .ok_or(format!("It asks for no {method:?}"))?;
    Ok(implementations_for(action_demands)?
        .swap_remove(at)
        .interface)
}

/// The implementation of `method` by `agent`, who took `dependency` of the run `parent` over.
pub async fn implementation(
    db: &PgPool,
    parent: i64,
    dependency: &str,
    method: &str,
    agent: i64,
) -> BackendResult<i64> {
    let demands: Option<Value> = sqlx::query_scalar(
        "SELECT d.action_demands FROM facade_task t
           JOIN facade_dependency d ON d.implementation_id = t.implementation_id AND d.key = $2
          WHERE t.id = $1 ORDER BY d.id LIMIT 1",
    )
    .bind(parent)
    .bind(dependency)
    .fetch_optional(db)
    .await?;
    let interface =
        interface_for(&demands.unwrap_or(Value::Null), method).map_err(BackendError::Refused)?;
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_implementation WHERE agent_id = $1 AND interface = $2",
    )
    .bind(agent)
    .bind(&interface)
    .fetch_optional(db)
    .await?;
    found.ok_or(BackendError::Refused(format!(
        "{dependency:?} was taken over by a person who does not do {method:?} any more."
    )))
}

#[derive(sqlx::FromRow)]
struct Move {
    parent: i64,
    dependency: String,
    method: String,
    organization: i64,
    root_user: Option<i64>,
    agent: i64,
    agent_name: String,
    is_thing: bool,
    manual: bool,
    action_demands: Value,
    state_demands: Value,
    slots: Option<Value>,
    /// What the run's dependencies are bound to.
    bound: Option<Value>,
}

impl Move {
    /// The arguments its agent was given other names for: the agent's name → the workflow's.
    fn arg_names(&self) -> HashMap<String, String> {
        let agent = self.agent.to_string();
        self.bound
            .as_ref()
            .and_then(|bound| bound.get(&self.dependency)?.as_array())
            .into_iter()
            .flatten()
            .find(|entry| entry.get("agent").and_then(Value::as_str) == Some(&agent))
            .and_then(|entry| Names::of_entry(entry).args.remove(&self.method))
            .into_iter()
            .flatten()
            .map(|(name, arg)| (arg, name))
            .collect()
    }
}

/// `principal` (a person, as their own agent) does the held carry `task` by hand, and with
/// `rest`, whatever else the run asks of that dependency until it ends.
pub async fn take_over(
    ctx: &Context,
    principal: &CallerContext,
    task: i64,
    rest: bool,
) -> BackendResult<i64> {
    let refuse = |why: String| Err(BackendError::Refused(why));
    if !crate::carry::is_waiting(&ctx.db, task).await? {
        return refuse("Only a move that waits can be taken over.".into());
    }
    let row: Option<Move> = sqlx::query_as(
        "SELECT t.parent_id AS parent, t.dependency, t.dependency_method AS method,
                a.organization_id AS organization, rc.user_id AS root_user, a.id AS agent,
                a.name AS agent_name, a.kind = 'THING' AS is_thing,
                d.manual, d.action_demands, d.state_demands, COALESCE(d.slots, d.locks) AS slots,
                p.dependencies AS bound
           FROM facade_task t
           JOIN facade_agent a ON a.id = t.agent_id
           JOIN facade_task p ON p.id = t.parent_id
           JOIN facade_dependency d ON d.implementation_id = p.implementation_id AND d.key = t.dependency
           LEFT JOIN facade_task r ON r.id = COALESCE(t.root_id, t.id)
           LEFT JOIN facade_caller rc ON rc.id = r.caller_id
          WHERE t.id = $1 AND t.dependency_method IS NOT NULL",
    )
    .bind(task)
    .fetch_optional(&ctx.db)
    .await?;
    let Some(held) = row.filter(|m| Some(m.organization) == principal.organization && !m.is_thing)
    else {
        return refuse(format!("Task {task} is no move of yours to take over."));
    };
    if held.root_user != Some(principal.user) && !coordinates(principal) {
        return Err(BackendError::Forbidden(
            "Only the user this run is for, or a coordinator, may take a move of it over.".into(),
        ));
    }
    let slots = held.slots.clone().unwrap_or(Value::Null);
    if let Some(why) = manual_refusal(
        held.manual,
        &held.action_demands,
        &held.state_demands,
        &slots,
    ) {
        return refuse(format!("This cannot be done by hand: {why}"));
    }
    let implementations =
        implementations_for(&held.action_demands).map_err(BackendError::Refused)?;
    let (person, _, _) = add_implementations(
        ctx,
        principal.client,
        principal.user,
        held.organization,
        &implementations,
    )
    .await
    .map_err(|e| BackendError::Refused(format!("It could not be taken on: {e}")))?;
    let mine = implementation(&ctx.db, held.parent, &held.dependency, &held.method, person).await?;
    let Target {
        action,
        implementation: mine,
    } = target(ctx, mine).await?;

    let note = |message: String, kind: &str| {
        (
            kind.to_owned(),
            NewEvent {
                message: Some(message),
                value: Some(json!({"taken_over": {
                    "dependency": held.dependency,
                    "from": held.agent.to_string(),
                    "to": person.to_string(),
                    "rest": rest,
                    "user": principal.user_sub,
                }})),
                ..NewEvent::default()
            },
        )
    };
    let mut tx = ctx.db.begin().await?;
    // Waiting still: nobody decided it, and it was never handed to its agent.
    let mut moves: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_task t
          WHERE (id = $1 OR ($2 AND parent_id = $3 AND dependency = $4 AND dependency_method = $5))
            AND latest_event_kind = 'HELD' AND is_done = false AND dispatch_attempts = 0
            AND NOT EXISTS (SELECT 1 FROM facade_taskevent e WHERE e.task_id = t.id AND e.kind = 'STARTED')
          ORDER BY id FOR UPDATE OF t",
    )
    .bind(task)
    .bind(rest)
    .bind(held.parent)
    .bind(&held.dependency)
    .bind(&held.method)
    .fetch_all(&mut *tx)
    .await?;
    if !moves.contains(&task) {
        return refuse("The move does not wait any more.".into());
    }
    // A person is asked for it as the workflow names it, not by the names its agent was given.
    let given = held.arg_names();
    let mut events = vec![];
    for &id in &moves {
        if !given.is_empty() {
            let args: Json<Map<String, Value>> =
                sqlx::query_scalar("SELECT args FROM facade_task WHERE id = $1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            sqlx::query("UPDATE facade_task SET args = $2 WHERE id = $1")
                .bind(id)
                .bind(Json(with_names(&args, &given)?))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "UPDATE facade_task
                SET agent_id = $2, implementation_id = $3, action_id = $4, code_hash = $5,
                    dependencies = '{}', state_requires = NULL,
                    revision = revision + 1, updated_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(person)
        .bind(mine.id)
        .bind(action.id)
        .bind(&mine.code_hash)
        .execute(&mut *tx)
        .await?;
        let (kind, event) = note(
            format!("Done by hand instead of {}", held.agent_name),
            "BOUND",
        );
        events.push(insert_event(&mut *tx, id, &kind, &event).await?);
    }
    if rest {
        sqlx::query(
            "UPDATE facade_task
                SET taken_over = COALESCE(taken_over, '{}'::jsonb) || jsonb_build_object($2::text,
                        jsonb_build_object('agent', $3::text, 'user', $4::text, 'at', now())),
                    revision = revision + 1, updated_at = now()
              WHERE id = $1",
        )
        .bind(held.parent)
        .bind(&held.dependency)
        .bind(person.to_string())
        .bind(&principal.user_sub)
        .execute(&mut *tx)
        .await?;
        let (kind, event) = note(
            format!(
                "{} is done by hand from here on, instead of {}",
                held.dependency, held.agent_name
            ),
            "LOG",
        );
        events.push(insert_event(&mut *tx, held.parent, &kind, &event).await?);
    }
    tx.commit().await?;
    if rest {
        signals::task_saved(ctx, held.parent, false).await;
    }
    for event in events {
        signals::task_event_created(ctx, event).await;
    }
    // The one asked for first: it is the one whose refusal is told.
    moves.retain(|&id| id != task);
    crate::holds::taken_over(ctx, principal, task).await?;
    for id in moves {
        if let Err(e) = crate::holds::taken_over(ctx, principal, id).await {
            tracing::warn!(
                task = id,
                "a move taken over with another was not released: {e}"
            );
        }
    }
    Ok(task)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_is_found_on_the_person_by_what_the_dependency_asks() {
        let definition = |key: &str| json!({"key": key, "name": key, "kind": "FUNCTION"});
        let demands = json!([
            {"key": "grip", "demand": {"key": "grip"}, "definition": definition("grip")},
            {"key": "carry", "demand": {"key": "carry"}, "definition": definition("carry")},
        ]);
        assert!(interface_for(&demands, "carry")
            .unwrap()
            .starts_with("carry@"));
        assert!(interface_for(&demands, "fly").is_err());
        let taken = json!({"arm": {"agent": "7"}});
        assert_eq!(agent_for(&taken, "arm"), Some(7));
        assert_eq!(agent_for(&Value::Null, "arm"), None);
    }
}
