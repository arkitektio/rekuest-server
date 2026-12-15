//! A scheduled task says it is upcoming shortly before `not_before` (`remind_upcoming_tasks`):
//! one LOG event without a message, `value = {"upcoming": {"at": not_before}}`.
//! `reminded_at` is the claim; reschedule and reassign clear it, so it reminds again.

use chrono::{DateTime, Utc};
use serde_json::json;

use crate::context::Context;
use crate::persist::transitions::{insert_event, NewEvent};
use crate::signals;

/// How long before `not_before` a task reminds when its assign did not say.
pub const DEFAULT_LEAD_SECONDS: i32 = 15 * 60;

/// Remind the scheduled tasks whose lead has begun; the count.
pub async fn remind_upcoming_tasks(ctx: &Context, limit: i64) -> Result<usize, sqlx::Error> {
    let due: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_task
          WHERE is_done = false AND dispatch_attempts = 0 AND not_before IS NOT NULL
            AND reminded_at IS NULL AND latest_event_kind <> 'HELD'
            AND COALESCE(remind_before_seconds, $2) > 0
            AND not_before > $1
            AND not_before - make_interval(secs => COALESCE(remind_before_seconds, $2)) <= $1
          ORDER BY not_before LIMIT $3",
    )
    .bind(Utc::now())
    .bind(DEFAULT_LEAD_SECONDS)
    .bind(limit)
    .fetch_all(&ctx.db)
    .await?;
    let mut reminded = 0;
    for task in due {
        let mut tx = ctx.db.begin().await?;
        let claimed: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE facade_task SET reminded_at = now()
              WHERE id = $1 AND reminded_at IS NULL AND is_done = false AND dispatch_attempts = 0
              RETURNING not_before",
        )
        .bind(task)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(at) = claimed else { continue };
        let event = insert_event(
            &mut *tx,
            task,
            "LOG",
            // No message: it would stay the task's `latest_message` after it starts.
            &NewEvent {
                value: Some(json!({"upcoming": {"at": at}})),
                ..NewEvent::default()
            },
        )
        .await?;
        tx.commit().await?;
        signals::task_saved(ctx, task, false).await;
        signals::task_event_created(ctx, event).await;
        reminded += 1;
    }
    Ok(reminded)
}
