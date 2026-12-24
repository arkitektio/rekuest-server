//! Teaching a route (RFC-2): a task of an implementation that `teaches` names two slots in its
//! `Teaching` argument and returns `handle` (and `points`). Only when it completes is the route
//! recorded, for the task's own agent: taught now, so fresh again.

use serde_json::{json, Value};
use sqlx::PgPool;

use crate::context::Context;
use crate::persist::transitions::{insert_event, NewEvent};

/// At most this many poses are kept to draw.
const MAX_POINTS: usize = 10_000;

/// A teaching task: its agent, what it teaches, its args, its last returns, its caller's user.
type Teaching = (i64, Value, Value, Option<Value>, Option<i64>);

/// Record what the completed task `task` taught, if it teaches. A route it cannot record, or
/// only without its points, is said on the task, never a reason to fail it.
pub async fn record(ctx: &Context, task: i64) -> Result<(), sqlx::Error> {
    let Some(why) = keep(&ctx.db, task).await? else {
        return Ok(());
    };
    let event = NewEvent {
        level: Some("WARN".into()),
        ..NewEvent::default()
    }
    .with_message(Some(why.into()));
    let event = insert_event(&ctx.db, task, "LOG", &event).await?;
    crate::signals::task_event_created(ctx, event).await;
    Ok(())
}

/// Keep the route `task` taught: what was lost of it, if anything.
async fn keep(db: &PgPool, task: i64) -> Result<Option<&'static str>, sqlx::Error> {
    let row: Option<Teaching> = sqlx::query_as(
        "SELECT t.agent_id, i.teaches, t.args, t.latest_returns, c.user_id
           FROM facade_task t
           JOIN facade_implementation i ON i.id = t.implementation_id
           LEFT JOIN facade_caller c ON c.id = t.caller_id
          WHERE t.id = $1 AND i.teaches IS NOT NULL",
    )
    .bind(task)
    .fetch_optional(db)
    .await?;
    let Some((mover, teaches, args, returns, user)) = row else {
        return Ok(None);
    };
    let port = teaches
        .get("port")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let slot_id = |key: &str| {
        args.get(port)
            .and_then(|t| t.get(key))
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<i64>().ok())
    };
    let handle = returns
        .as_ref()
        .and_then(|r| r.get("handle"))
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty());
    let (Some(from), Some(to), Some(handle)) = (slot_id("from_slot"), slot_id("to_slot"), handle)
    else {
        return Ok(Some(
            "The route was not recorded: teaching names two slots and returns a handle.",
        ));
    };
    let points = returns
        .as_ref()
        .and_then(|r| r.get("points"))
        .filter(|p| !p.is_null());
    let unreadable = points.is_some_and(|points| !poses(points));
    let points = points.filter(|_| !unreadable).cloned();
    let requires = teaches.get("requires").cloned().unwrap_or(json!([]));
    let conditions =
        (requires.as_array().is_some_and(|r| !r.is_empty())).then(|| json!({ "state": requires }));
    // Both slots exist, stand somewhere fixed and are no dynamic spots (they go when emptied).
    let recorded = sqlx::query(
        "INSERT INTO facade_taughtroute
                (mover_id, from_slot_id, to_slot_id, handle, conditions, points, taught_at, taught_by_id)
         SELECT $1, $2, $3, $4, $5, $6, now(), $7
          WHERE (SELECT count(*) FROM facade_slot WHERE id IN ($2, $3) AND NOT dynamic
                                                          AND affine_matrix IS NOT NULL) = 2
         ON CONFLICT (mover_id, from_slot_id, to_slot_id) DO UPDATE
            SET handle = excluded.handle, conditions = excluded.conditions,
                points = excluded.points, taught_at = now(), taught_by_id = excluded.taught_by_id",
    )
    .bind(mover)
    .bind(from)
    .bind(to)
    .bind(handle)
    .bind(conditions)
    .bind(points)
    .bind(user)
    .execute(db)
    .await?;
    if recorded.rows_affected() == 0 {
        return Ok(Some(
            "The route was not recorded: one of its slots is gone, dynamic or nowhere fixed.",
        ));
    }
    Ok(unreadable
        .then_some("The route was recorded without its points: they are no list of 4x4 poses."))
}

/// A list of at most [`MAX_POINTS`] row-major 4x4s of finite numbers.
fn poses(points: &Value) -> bool {
    points.as_array().is_some_and(|list| {
        list.len() <= MAX_POINTS
            && list.iter().all(|pose| {
                pose.as_array().is_some_and(|m| {
                    m.len() == 16 && m.iter().all(|v| v.as_f64().is_some_and(f64::is_finite))
                })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lists_of_4x4_poses_are_kept() {
        let identity: Vec<f64> = (0..16)
            .map(|i| if i % 5 == 0 { 1.0 } else { 0.0 })
            .collect();
        assert!(poses(&json!([identity, identity])));
        assert!(poses(&json!([])));
        assert!(!poses(&json!([[1.0, 2.0, 3.0]])));
        assert!(!poses(&json!({"a": 1})));
        assert!(!poses(&json!([vec![Value::Null; 16]])));
    }
}
