//! Changing a scheduled task before it is dispatched: `reschedule` moves it, `reassign` gives
//! it to another agent (RFC-1, part 1).
//!
//! Only a task that waits (`not_before` set, never dispatched) changes. Its caller may change
//! it, and a coordinator anyone's. Reassign re-runs the agent-specific half of an assign
//! (implementation, state requirements, dependency tree, `on_lost`, code hash, estimate) for
//! the new agent; a refusal goes back to whoever asked.

use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::types::Json;

use sqlx::Acquire;

use crate::backend::{
    self, action_row, agent_can_take, build_dependency_dict, check_plans_for_others, coordinates,
    implementation_on, implementation_row, lost_policy, parse_id, scheduled_for, ActionRow,
    BackendError, BackendResult, ImplementationRow,
};
use crate::caller_context::CallerContext;
use crate::context::Context;
use crate::messages::StateRequirement;
use crate::persist::transitions::{insert_event, update_task_kind, NewEvent};
use crate::signals;

#[derive(sqlx::FromRow)]
struct Waiting {
    is_done: bool,
    not_before: Option<DateTime<Utc>>,
    dispatch_attempts: i16,
    latest_event_kind: String,
    action_id: i64,
    agent_id: i64,
    implementation_id: Option<i64>,
    args: Option<Json<Value>>,
    state_requires: Option<Json<Vec<StateRequirement>>>,
    on_lost: Option<String>,
    duration_explicit: bool,
    caller_user: Option<i64>,
    caller_client: Option<i64>,
    organization: Option<i64>,
}

/// The task, locked, if it waits: scheduled, never dispatched.
async fn lock_waiting(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
) -> BackendResult<Waiting> {
    let row: Option<Waiting> = sqlx::query_as(
        "SELECT t.is_done, t.not_before, t.dispatch_attempts, t.latest_event_kind, t.action_id,
                t.agent_id, t.implementation_id, t.args, t.state_requires, t.on_lost,
                t.duration_explicit, c.user_id AS caller_user, c.client_id AS caller_client,
                c.organization_id AS organization
           FROM facade_task t LEFT JOIN facade_caller c ON c.id = t.caller_id
          WHERE t.id = $1 FOR UPDATE OF t",
    )
    .bind(task)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(BackendError::Refused(format!("Task {task} does not exist")));
    };
    if row.is_done || row.not_before.is_none() || row.dispatch_attempts != 0 {
        return Err(BackendError::Refused(
            "Only a scheduled task that has not been dispatched yet can be changed.".into(),
        ));
    }
    Ok(row)
}

/// The task, locked, if it waits and `principal` may change its schedule.
async fn lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &CallerContext,
    task: i64,
) -> BackendResult<Waiting> {
    let row = lock_waiting(tx, task).await?;
    if row.organization.is_none() || row.organization != principal.organization {
        return Err(BackendError::Forbidden(format!(
            "Task {task} is not in your organization."
        )));
    }
    if row.caller_user != Some(principal.user) && !coordinates(principal) {
        return Err(BackendError::Forbidden(format!(
            "Only the task's caller, or a {}, may change its schedule.",
            backend::COORDINATOR_ROLE
        )));
    }
    Ok(row)
}

/// A line in the task's log saying what changed and who changed it.
async fn note(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    kind: &str,
    message: String,
    value: Value,
) -> BackendResult<i64> {
    Ok(insert_event(
        &mut **tx,
        task,
        kind,
        &NewEvent {
            message: Some(message),
            value: Some(value),
            ..NewEvent::default()
        },
    )
    .await?)
}

/// Move a scheduled task (`reschedule`). A time that has passed makes it due at once.
pub async fn reschedule(
    ctx: &Context,
    principal: &CallerContext,
    task: &str,
    not_before: DateTime<Utc>,
    duration_seconds: Option<i64>,
) -> BackendResult<i64> {
    let task = parse_id(task)?;
    if let Some(seconds) = duration_seconds {
        if seconds < 1 || seconds > i32::MAX as i64 {
            return Err(BackendError::Refused(
                "duration_seconds must be a positive number of seconds.".into(),
            ));
        }
    }
    let mut tx = ctx.db.begin().await?;
    let row = lock(&mut tx, principal, task).await?;
    sqlx::query(
        "UPDATE facade_task
            SET not_before = $2,
                duration_seconds = COALESCE($3, duration_seconds),
                duration_explicit = duration_explicit OR $3 IS NOT NULL,
                reminded_at = NULL,
                revision = revision + 1, updated_at = now()
          WHERE id = $1",
    )
    .bind(task)
    .bind(not_before)
    .bind(duration_seconds.map(|s| s as i32))
    .execute(&mut *tx)
    .await?;
    let event = note(
        &mut tx,
        task,
        "LOG",
        format!("Rescheduled to {}", not_before.to_rfc3339()),
        json!({
            "rescheduled": {
                "from": row.not_before,
                "to": not_before,
                "duration_seconds": duration_seconds,
                "user": principal.user_sub,
            }
        }),
    )
    .await?;
    tx.commit().await?;
    signals::task_saved(ctx, task, false).await;
    signals::task_event_created(ctx, event).await;
    Ok(task)
}

/// Give a scheduled task to another agent (`reassign`): its implementation of the task's
/// action, or the implementation named. Checked as an assign to that agent would be.
pub async fn reassign(
    ctx: &Context,
    principal: &CallerContext,
    task: &str,
    agent: Option<&str>,
    implementation: Option<&str>,
) -> BackendResult<i64> {
    let task = parse_id(task)?;
    let Some(organization) = principal.organization else {
        return Err(BackendError::Refused(
            "Cannot reassign without an organization".into(),
        ));
    };
    let mut tx = ctx.db.begin().await?;
    let row = lock(&mut tx, principal, task).await?;
    if row.latest_event_kind == "HELD" {
        return Err(BackendError::Refused(
            "A held task is decided first, then reassigned.".into(),
        ));
    }
    let later = scheduled_for(row.not_before);
    let action = action_row(&ctx.db, row.action_id).await?;
    let new = match (implementation, agent) {
        (Some(implementation), _) => {
            let implementation = implementation_row(ctx, parse_id(implementation)?).await?;
            if implementation.action_id != action.id {
                return Err(BackendError::Refused(format!(
                    "Implementation {} is not of the task's action {}.",
                    implementation.id, action.name
                )));
            }
            if implementation.higher_order_for_id.is_some() {
                return Err(BackendError::Refused(
                    "A scheduled task cannot be given to a higher-order implementation.".into(),
                ));
            }
            if !agent_can_take(ctx, implementation.agent_id, later).await? {
                return Err(BackendError::Refused(
                    "Agent is not available (not connected, and not a webhook agent)".into(),
                ));
            }
            implementation
        }
        (None, Some(agent)) => {
            implementation_on(ctx, &action, organization, parse_id(agent)?, later).await?
        }
        (None, None) => {
            return Err(BackendError::Refused(
                "Name the agent or the implementation to give the task to.".into(),
            ))
        }
    };
    if later {
        check_plans_for_others(&ctx.db, principal, new.agent_id).await?;
    }
    bind_to(
        ctx,
        &mut tx,
        task,
        &row,
        &action,
        &new,
        principal,
        organization,
    )
    .await?;
    let event = note(
        &mut tx,
        task,
        "BOUND",
        format!("Reassigned to agent {}", new.agent_id),
        json!({
            "reassigned": {
                "from": {"agent": row.agent_id.to_string(), "implementation": row.implementation_id.map(|i| i.to_string())},
                "to": {"agent": new.agent_id.to_string(), "implementation": new.id.to_string()},
                "user": principal.user_sub,
            }
        }),
    )
    .await?;
    tx.commit().await?;
    signals::task_saved(ctx, task, false).await;
    signals::task_event_created(ctx, event).await;
    Ok(task)
}

/// Bind the locked task to `new`: the agent-specific checks of an assign, then the row.
#[allow(clippy::too_many_arguments)]
async fn bind_to(
    ctx: &Context,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    row: &Waiting,
    action: &ActionRow,
    new: &ImplementationRow,
    principal: &CallerContext,
    organization: i64,
) -> BackendResult<()> {
    let requirements = row.state_requires.clone().map(|r| r.0).unwrap_or_default();
    crate::state_requires::check(&ctx.db, new.agent_id, &requirements).await?;
    lost_policy(ctx, row.on_lost.as_deref(), action.id, new.id).await?;
    let dependencies = build_dependency_dict(ctx, new.id, principal, &[]).await?;
    let args = match row.args.clone().map(|a| a.0) {
        Some(Value::Object(args)) => args,
        _ => Default::default(),
    };
    let duration = if row.duration_explicit {
        None
    } else {
        Some(
            backend::task_duration(&ctx.db, None, new.id, organization, &args)
                .await?
                .0,
        )
    };
    sqlx::query(
        "UPDATE facade_task
            SET implementation_id = $2, agent_id = $3, code_hash = $4, dependencies = $5,
                duration_seconds = COALESCE($6, duration_seconds),
                reminded_at = NULL,
                revision = revision + 1, updated_at = now()
          WHERE id = $1",
    )
    .bind(task)
    .bind(new.id)
    .bind(new.agent_id)
    .bind(&new.code_hash)
    .bind(Json(Value::Object(dependencies)))
    .bind(duration)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Hold a scheduled task for its caller's decision (a task trigger's `HOLD`). False when it
/// was held already.
pub async fn hold(ctx: &Context, task: i64, cause: Value, message: String) -> BackendResult<bool> {
    let mut tx = ctx.db.begin().await?;
    let row = lock_waiting(&mut tx, task).await?;
    if row.latest_event_kind == "HELD" {
        return Ok(false);
    }
    update_task_kind(&mut tx, task, "HELD", false).await?;
    let mut value = json!({"kind": "trigger"});
    value["cause"] = cause;
    let event = note(&mut tx, task, "HELD", message, value).await?;
    tx.commit().await?;
    signals::task_saved(ctx, task, false).await;
    signals::task_event_created(ctx, event).await;
    Ok(true)
}

/// Give a scheduled task to another agent that can take it (a task trigger's
/// `REASSIGN_IF_POSSIBLE`); the agent, or `None` when none can. Checked as the task's caller,
/// so another person's agent is never chosen.
pub async fn reassign_if_possible(
    ctx: &Context,
    task: i64,
    cause: Value,
) -> BackendResult<Option<i64>> {
    let mut tx = ctx.db.begin().await?;
    let row = lock_waiting(&mut tx, task).await?;
    if row.latest_event_kind == "HELD" {
        return Err(BackendError::Refused(
            "A held task is decided first, then reassigned.".into(),
        ));
    }
    let (Some(user), Some(client), Some(organization)) =
        (row.caller_user, row.caller_client, row.organization)
    else {
        return Err(BackendError::Refused("The task has no caller.".into()));
    };
    let principal = CallerContext::load(&ctx.db, user, client, Some(organization), vec![]).await?;
    let action = action_row(&ctx.db, row.action_id).await?;
    let candidates: Vec<i64> = sqlx::query_scalar(
        "SELECT i.id FROM facade_implementation i JOIN facade_agent a ON a.id = i.agent_id
          WHERE i.action_id = $1 AND i.higher_order_for_id IS NULL AND a.organization_id = $2
            AND a.id <> $3 AND NOT a.blocked AND a.kind <> 'THING'
            AND (a.kind <> 'HUMAN' OR a.user_id = $4)
          ORDER BY i.id",
    )
    .bind(action.id)
    .bind(organization)
    .bind(row.agent_id)
    .bind(user)
    .fetch_all(&mut *tx)
    .await?;
    let later = scheduled_for(row.not_before);
    for candidate in candidates {
        let new = implementation_row(ctx, candidate).await?;
        if !agent_can_take(ctx, new.agent_id, later).await? {
            continue;
        }
        let mut attempt = tx.begin().await?;
        let bound = bind_to(
            ctx,
            &mut attempt,
            task,
            &row,
            &action,
            &new,
            &principal,
            organization,
        )
        .await;
        if bound.is_err() {
            attempt.rollback().await?;
            continue;
        }
        attempt.commit().await?;
        let event = note(
            &mut tx,
            task,
            "BOUND",
            format!("Reassigned to agent {} by a trigger", new.agent_id),
            json!({
                "reassigned": {
                    "from": {"agent": row.agent_id.to_string(), "implementation": row.implementation_id.map(|i| i.to_string())},
                    "to": {"agent": new.agent_id.to_string(), "implementation": new.id.to_string()},
                    "cause": cause,
                }
            }),
        )
        .await?;
        tx.commit().await?;
        signals::task_saved(ctx, task, false).await;
        signals::task_event_created(ctx, event).await;
        return Ok(Some(new.agent_id));
    }
    Ok(None)
}
