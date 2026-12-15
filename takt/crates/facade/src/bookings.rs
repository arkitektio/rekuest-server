//! Bookings: when a thing (`@mikro/setup:1`) is taken by a task (RFC-1, part 2;
//! `facade/models/booking.py`).
//!
//! Scheduling, not enforcement. A booking has no times of its own: it spans its task, from
//! `not_before` (or its dispatch, or creation) to `finished_at`, or, while the task is not
//! finished, to the later of now and start + `duration_seconds`. A task that runs over keeps
//! its booking; a cancelled one gives it up.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::backend::{BackendError, BackendResult};

/// A thing a task occupies (`ResourceInputModel`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    pub identifier: String,
    pub object: String,
}

/// When a booking of task `t` starts.
pub const SPAN_START: &str = "COALESCE(t.not_before, t.dispatched_at, t.created_at)";

/// When a booking of task `t` ends.
pub const SPAN_END: &str = "COALESCE(t.finished_at, GREATEST(now(), \
     COALESCE(t.not_before, t.dispatched_at, t.created_at) \
     + make_interval(secs => COALESCE(t.duration_seconds, 3600))))";

/// How many times [`first_free`] moves past a booking before it gives up.
const MAX_STEPS: usize = 1000;

/// The resources, each once, refused unless each names a structure object.
pub fn checked(resources: &[Resource]) -> BackendResult<Vec<Resource>> {
    let mut seen: Vec<Resource> = vec![];
    for resource in resources {
        let shaped = resource
            .identifier
            .strip_prefix('@')
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(service, name)| {
                !service.is_empty() && !name.is_empty() && !name.contains('/')
            });
        if !shaped || resource.object.is_empty() {
            return Err(BackendError::Refused(format!(
                "A resource is a structure object (`@service/name` and an id), not {:?}:{:?}.",
                resource.identifier, resource.object
            )));
        }
        if !seen.contains(resource) {
            seen.push(resource.clone());
        }
    }
    Ok(seen)
}

/// The first time at or after `from` when every resource is free for `seconds`.
pub async fn first_free(
    db: &sqlx::PgPool,
    organization: i64,
    resources: &[Resource],
    from: DateTime<Utc>,
    seconds: i64,
) -> BackendResult<DateTime<Utc>> {
    let identifiers: Vec<&str> = resources.iter().map(|r| r.identifier.as_str()).collect();
    let objects: Vec<&str> = resources.iter().map(|r| r.object.as_str()).collect();
    let taken: Vec<(DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(&format!(
        "SELECT {SPAN_START}, {SPAN_END}
           FROM facade_booking b JOIN facade_task t ON t.id = b.task_id
          WHERE b.organization_id = $1
            AND (b.identifier, b.object) IN (SELECT * FROM UNNEST($2::text[], $3::text[]))
            AND {SPAN_END} > $4"
    ))
    .bind(organization)
    .bind(&identifiers)
    .bind(&objects)
    .bind(from)
    .fetch_all(db)
    .await?;
    let length = chrono::Duration::seconds(seconds);
    let mut at = from;
    for _ in 0..MAX_STEPS {
        let clash = taken
            .iter()
            .filter(|(start, end)| *start < at + length && *end > at)
            .map(|(_, end)| *end)
            .max();
        match clash {
            Some(end) => at = end,
            None => return Ok(at),
        }
    }
    Err(BackendError::Refused(
        "No free time found for what this task books.".into(),
    ))
}

/// Book the resources for `task`, in the assign's transaction.
pub async fn insert(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    organization: i64,
    resources: &[Resource],
) -> Result<(), sqlx::Error> {
    for resource in resources {
        sqlx::query(
            "INSERT INTO facade_booking (task_id, organization_id, identifier, object, created_at)
             VALUES ($1, $2, $3, $4, now())",
        )
        .bind(task)
        .bind(organization)
        .bind(&resource.identifier)
        .bind(&resource.object)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}
