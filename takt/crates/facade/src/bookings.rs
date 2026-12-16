//! Bookings: when a thing is taken by a task (RFC-1, part 2; RFC-2; `facade/models/booking.py`).
//!
//! Scheduling, not enforcement. A booking has no times of its own: it spans its task, from
//! `not_before` (or its dispatch, or creation) to `finished_at`, or, while the task is not
//! finished, to the later of now and start + `duration_seconds`. A task that runs over keeps
//! its booking; a cancelled one gives it up.
//!
//! A booking names a thing as `(identifier, object)`. When an agent's booking profile
//! (`Resource`) is it (named by id, by its agent, or linking that pair), the booking also keeps
//! the profile, whose capacity, hours and blocks decide when it is free; a profile with no link
//! is booked as `@rekuest/agent:<id>`. An agent is also taken by its own planned or started work
//! (`OWN_WORK`), never stored as bookings. A person's booking carries their answer (advisory).

use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;

use crate::backend::{BackendError, BackendResult};

/// What a task occupies (`ResourceInputModel`): a profile by id, an agent (a person, a thing),
/// or a structure object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub object: Option<String>,
    /// A booking profile by id.
    #[serde(default)]
    pub resource: Option<String>,
    /// An agent by id: its profile, made for a person or a thing on its first booking.
    #[serde(default)]
    pub agent: Option<String>,
    /// Hold the task at its time unless this person accepted.
    #[serde(default)]
    pub must_confirm: bool,
    /// Book a person as accepted (coordinators only: a roster).
    #[serde(default)]
    pub accepted: bool,
}

/// What an agent's booking is named as when its profile links nothing.
pub const AGENT_IDENTIFIER: &str = "@rekuest/agent";

/// A thing as booked: its pair, its profile and agent if it has them, and a person's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Booked {
    pub identifier: String,
    pub object: String,
    pub resource: Option<i64>,
    pub agent: Option<i64>,
    pub answer: Option<&'static str>,
    pub must_confirm: bool,
}

/// When a booking of task `t` starts.
pub const SPAN_START: &str = "COALESCE(t.not_before, t.dispatched_at, t.created_at)";

/// When a booking of task `t` ends.
pub const SPAN_END: &str = "COALESCE(t.finished_at, GREATEST(now(), \
     COALESCE(t.not_before, t.dispatched_at, t.created_at) \
     + make_interval(secs => COALESCE(t.duration_seconds, 3600))))";

/// Which of an agent's own tasks occupy it: planned or started work, not an unopened inbox item.
pub const OWN_WORK: &str = "(t.not_before IS NOT NULL OR t.picked_up_at IS NOT NULL)";

/// How many start times [`first_free`] tries before it gives up.
const MAX_STEPS: usize = 5000;
/// How far ahead [`first_free`] looks for opening hours.
const HORIZON_DAYS: u64 = 366;

fn refused(message: String) -> BackendError {
    BackendError::Refused(message)
}

fn shaped(identifier: &str) -> bool {
    identifier
        .strip_prefix('@')
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(service, name)| {
            !service.is_empty() && !name.is_empty() && !name.contains('/')
        })
}

/// The resources, each once, refused unless each names one thing.
pub fn checked(resources: &[Resource]) -> BackendResult<Vec<Resource>> {
    let mut seen: Vec<Resource> = vec![];
    for resource in resources {
        let named = [
            resource.resource.is_some(),
            resource.agent.is_some(),
            resource.identifier.is_some() || resource.object.is_some(),
        ];
        let pair_ok = match (&resource.identifier, &resource.object) {
            (Some(identifier), Some(object)) => shaped(identifier) && !object.is_empty(),
            (None, None) => true,
            _ => false,
        };
        if named.iter().filter(|n| **n).count() != 1 || !pair_ok {
            return Err(refused(format!(
                "A resource is a profile id, an agent id, or a structure object (`@service/name` and an id), not {resource:?}."
            )));
        }
        if !seen.contains(resource) {
            seen.push(resource.clone());
        }
    }
    Ok(seen)
}

#[derive(sqlx::FromRow)]
struct Profile {
    id: i64,
    agent_id: i64,
    link_identifier: Option<String>,
    link_object: Option<String>,
}

const PROFILE: &str = "SELECT id, agent_id, link_identifier, link_object FROM facade_resource";

fn booked_as(profile: Profile) -> Booked {
    let (identifier, object) = match (profile.link_identifier, profile.link_object) {
        (Some(identifier), Some(object)) => (identifier, object),
        _ => (AGENT_IDENTIFIER.into(), profile.agent_id.to_string()),
    };
    Booked {
        identifier,
        object,
        resource: Some(profile.id),
        agent: Some(profile.agent_id),
        answer: None,
        must_confirm: false,
    }
}

fn id_of(text: &str, what: &str) -> BackendResult<i64> {
    text.parse()
        .map_err(|_| refused(format!("No {what} {text} in your organization.")))
}

/// The profile of `agent`, made for a person or a thing that has none; None for another agent
/// without one (booked by its pair alone).
async fn profile_of_agent(
    db: &sqlx::PgPool,
    organization: i64,
    agent: i64,
) -> BackendResult<(Option<Profile>, String)> {
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1 AND organization_id = $2")
            .bind(agent)
            .bind(organization)
            .fetch_optional(db)
            .await?;
    let kind = kind.ok_or_else(|| refused(format!("No agent {agent} in your organization.")))?;
    if matches!(kind.as_str(), "HUMAN" | "THING") {
        sqlx::query(
            "INSERT INTO facade_resource (organization_id, agent_id, capacity, timezone, created_at)
             VALUES ($1, $2, 1, 'UTC', now()) ON CONFLICT (agent_id) DO NOTHING",
        )
        .bind(organization)
        .bind(agent)
        .execute(db)
        .await?;
    }
    let profile = sqlx::query_as(&format!("{PROFILE} WHERE agent_id = $1"))
        .bind(agent)
        .fetch_optional(db)
        .await?;
    Ok((profile, kind))
}

/// Who books: their user, and whether they coordinate (may book people as accepted).
#[derive(Debug, Clone, Copy)]
pub struct Booker {
    pub user: i64,
    pub coordinator: bool,
}

/// What `resources` book, each once.
pub async fn resolve(
    db: &sqlx::PgPool,
    organization: i64,
    booker: Booker,
    resources: &[Resource],
) -> BackendResult<Vec<Booked>> {
    let mut booked: Vec<Booked> = vec![];
    for resource in resources {
        let agent = match (&resource.agent, &resource.identifier, &resource.object) {
            (Some(agent), _, _) => Some(id_of(agent, "agent")?),
            (None, Some(identifier), Some(object)) if identifier == AGENT_IDENTIFIER => {
                Some(id_of(object, "agent")?)
            }
            _ => None,
        };
        let (mut next, kind) = if let Some(agent) = agent {
            match profile_of_agent(db, organization, agent).await? {
                (Some(profile), kind) => (booked_as(profile), kind),
                (None, kind) => (
                    Booked {
                        identifier: AGENT_IDENTIFIER.into(),
                        object: agent.to_string(),
                        resource: None,
                        agent: Some(agent),
                        answer: None,
                        must_confirm: false,
                    },
                    kind,
                ),
            }
        } else if let Some(id) = &resource.resource {
            let profile: Profile =
                sqlx::query_as(&format!("{PROFILE} WHERE id = $1 AND organization_id = $2"))
                    .bind(id_of(id, "resource")?)
                    .bind(organization)
                    .fetch_optional(db)
                    .await?
                    .ok_or_else(|| refused(format!("No resource {id} in your organization.")))?;
            let kind: String = sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1")
                .bind(profile.agent_id)
                .fetch_one(db)
                .await?;
            (booked_as(profile), kind)
        } else {
            let (identifier, object) = (
                resource.identifier.clone().unwrap_or_default(),
                resource.object.clone().unwrap_or_default(),
            );
            let linked: Option<Profile> = sqlx::query_as(&format!(
                "{PROFILE} WHERE organization_id = $1 AND link_identifier = $2 AND link_object = $3"
            ))
            .bind(organization)
            .bind(&identifier)
            .bind(&object)
            .fetch_optional(db)
            .await?;
            match linked {
                Some(profile) => {
                    let kind: String =
                        sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1")
                            .bind(profile.agent_id)
                            .fetch_one(db)
                            .await?;
                    (booked_as(profile), kind)
                }
                None => (
                    Booked {
                        identifier,
                        object,
                        resource: None,
                        agent: None,
                        answer: None,
                        must_confirm: false,
                    },
                    String::new(),
                ),
            }
        };
        if kind == "HUMAN" {
            let person: i64 = sqlx::query_scalar("SELECT user_id FROM facade_agent WHERE id = $1")
                .bind(next.agent)
                .fetch_one(db)
                .await?;
            if resource.accepted && person != booker.user && !booker.coordinator {
                return Err(refused(
                    "Booking someone as accepted needs the rekuest_coordinator role: ask them instead."
                        .into(),
                ));
            }
            next.answer = Some(if person == booker.user || resource.accepted {
                "ACCEPTED"
            } else {
                "REQUESTED"
            });
            next.must_confirm = resource.must_confirm;
        } else if resource.must_confirm || resource.accepted {
            return Err(refused(
                "Only a person's booking is answered: mustConfirm and accepted are for people."
                    .into(),
            ));
        }
        if !booked
            .iter()
            .any(|b| b.identifier == next.identifier && b.object == next.object)
        {
            booked.push(next);
        }
    }
    Ok(booked)
}

/// One opening of a resource's week (`Resource.weekly`).
#[derive(Debug, Clone, Deserialize)]
struct Opening {
    weekday: u32,
    opens: String,
    closes: String,
}

#[derive(sqlx::FromRow)]
struct ResourceRow {
    capacity: i32,
    timezone: String,
    weekly: Option<Json<Vec<Opening>>>,
}

type Span = (DateTime<Utc>, DateTime<Utc>);

/// When one booked thing is taken, closed or open.
struct Availability {
    capacity: usize,
    hours: Option<(Tz, Vec<Opening>)>,
    taken: Vec<Span>,
    blocked: Vec<Span>,
}

fn clock(text: &str) -> Option<(NaiveTime, bool)> {
    if text == "24:00" {
        return Some((NaiveTime::MIN, true));
    }
    NaiveTime::parse_from_str(text, "%H:%M")
        .ok()
        .map(|t| (t, false))
}

/// A wall-clock time as an instant: a repeated one is its first, a skipped one an hour later
/// (as `facade/models/resource.py` maps it).
fn local(tz: &Tz, day: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    let naive = day.and_time(time);
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(naive + chrono::Duration::hours(1)))
                .earliest()
        })
        .map(|t| t.with_timezone(&Utc))
}

impl Availability {
    /// The open spans of `day` (its own wall clock), in UTC.
    fn openings_on(&self, day: NaiveDate) -> Vec<Span> {
        let Some((tz, week)) = &self.hours else {
            return vec![];
        };
        week.iter()
            .filter(|o| o.weekday == day.weekday().num_days_from_monday())
            .filter_map(|o| {
                let (opens, _) = clock(&o.opens)?;
                let (closes, midnight) = clock(&o.closes)?;
                let end_day = if midnight || closes <= opens {
                    day.checked_add_days(Days::new(1))?
                } else {
                    day
                };
                Some((local(tz, day, opens)?, local(tz, end_day, closes)?))
            })
            .collect()
    }

    fn local_day(&self, at: DateTime<Utc>) -> NaiveDate {
        match &self.hours {
            Some((tz, _)) => at.with_timezone(tz).date_naive(),
            None => at.date_naive(),
        }
    }

    fn inside_hours(&self, at: DateTime<Utc>, end: DateTime<Utc>) -> bool {
        if self.hours.is_none() {
            return true;
        }
        let day = self.local_day(at);
        [day.pred_opt(), Some(day)]
            .into_iter()
            .flatten()
            .flat_map(|d| self.openings_on(d))
            .any(|(open, close)| open <= at && close >= end)
    }

    fn fits(&self, at: DateTime<Utc>, end: DateTime<Utc>) -> bool {
        if self.blocked.iter().any(|(s, e)| *s < end && *e > at) {
            return false;
        }
        if !self.inside_hours(at, end) {
            return false;
        }
        // Most bookings at once inside [at, end): below capacity leaves room for one more.
        let mut events: Vec<(DateTime<Utc>, i32)> = vec![];
        for (s, e) in self.taken.iter().filter(|(s, e)| *s < end && *e > at) {
            events.push(((*s).max(at), 1));
            events.push(((*e).min(end), -1));
        }
        events.sort_by_key(|(t, delta)| (*t, *delta));
        let (mut now, mut most) = (0i32, 0i32);
        for (_, delta) in events {
            now += delta;
            most = most.max(now);
        }
        (most as usize) < self.capacity
    }

    /// The times after `from` where this thing may start being free: ends of bookings and blocks,
    /// and openings.
    fn candidates(&self, from: DateTime<Utc>, out: &mut Vec<DateTime<Utc>>) {
        out.extend(
            self.taken
                .iter()
                .chain(&self.blocked)
                .map(|(_, e)| *e)
                .filter(|e| *e > from),
        );
        if self.hours.is_some() {
            let first = self
                .local_day(from)
                .pred_opt()
                .unwrap_or(self.local_day(from));
            for offset in 0..=HORIZON_DAYS {
                let Some(day) = first.checked_add_days(Days::new(offset)) else {
                    break;
                };
                out.extend(
                    self.openings_on(day)
                        .into_iter()
                        .map(|(open, _)| open)
                        .filter(|o| *o > from),
                );
            }
        }
    }
}

async fn availability(
    db: &sqlx::PgPool,
    organization: i64,
    thing: &Booked,
    from: DateTime<Utc>,
) -> BackendResult<Availability> {
    let taken: Vec<Span> = sqlx::query_as(&format!(
        "SELECT {SPAN_START}, {SPAN_END}
           FROM facade_booking b JOIN facade_task t ON t.id = b.task_id
          WHERE b.organization_id = $1
            AND ((b.identifier = $2 AND b.object = $3) OR b.resource_id = $4)
            AND {SPAN_END} > $5 AND {SPAN_END} > {SPAN_START}
         UNION ALL
         SELECT {SPAN_START}, {SPAN_END} FROM facade_task t
          WHERE t.agent_id = $6 AND {OWN_WORK}
            AND {SPAN_END} > $5 AND {SPAN_END} > {SPAN_START}"
    ))
    .bind(organization)
    .bind(&thing.identifier)
    .bind(&thing.object)
    .bind(thing.resource)
    .bind(from)
    .bind(thing.agent)
    .fetch_all(db)
    .await?;
    let Some(resource) = thing.resource else {
        return Ok(Availability {
            capacity: 1,
            hours: None,
            taken,
            blocked: vec![],
        });
    };
    let row: ResourceRow =
        sqlx::query_as("SELECT capacity, timezone, weekly FROM facade_resource WHERE id = $1")
            .bind(resource)
            .fetch_one(db)
            .await?;
    let blocked: Vec<Span> = sqlx::query_as(
        "SELECT start, \"end\" FROM facade_resourceblock WHERE resource_id = $1 AND \"end\" > $2",
    )
    .bind(resource)
    .bind(from)
    .fetch_all(db)
    .await?;
    let tz: Tz = row.timezone.parse().unwrap_or(chrono_tz::UTC);
    Ok(Availability {
        capacity: row.capacity.max(1) as usize,
        hours: row.weekly.map(|week| (tz, week.0)),
        taken,
        blocked,
    })
}

/// The first time at or after `from` when every thing is free for `seconds`: below its capacity,
/// inside its hours, and not blocked.
pub async fn first_free(
    db: &sqlx::PgPool,
    organization: i64,
    things: &[Booked],
    from: DateTime<Utc>,
    seconds: i64,
) -> BackendResult<DateTime<Utc>> {
    let mut each = vec![];
    for thing in things {
        each.push(availability(db, organization, thing, from).await?);
    }
    let length = chrono::Duration::seconds(seconds);
    let mut candidates = vec![from];
    for one in &each {
        one.candidates(from, &mut candidates);
    }
    candidates.sort();
    candidates.dedup();
    for at in candidates.into_iter().take(MAX_STEPS) {
        if each.iter().all(|one| one.fits(at, at + length)) {
            return Ok(at);
        }
    }
    Err(refused(
        "No free time found for what this task books.".into(),
    ))
}

/// Book the things for `task`, in the assign's transaction.
pub async fn insert(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    organization: i64,
    things: &[Booked],
) -> Result<(), sqlx::Error> {
    for thing in things {
        sqlx::query(
            "INSERT INTO facade_booking (task_id, organization_id, identifier, object, resource_id,
                                         answer, answered_at, must_confirm, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, CASE WHEN $6 = 'ACCEPTED' THEN now() END, $7, now())",
        )
        .bind(task)
        .bind(organization)
        .bind(&thing.identifier)
        .bind(&thing.object)
        .bind(thing.resource)
        .bind(thing.answer)
        .bind(thing.must_confirm)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn weekdays_9_to_17() -> Vec<Opening> {
        (0..5)
            .map(|weekday| Opening {
                weekday,
                opens: "09:00".into(),
                closes: "17:00".into(),
            })
            .collect()
    }

    #[test]
    fn a_resource_with_room_left_fits_one_more() {
        let incubator = Availability {
            capacity: 2,
            hours: None,
            taken: vec![(at("2026-12-16T10:00:00Z"), at("2026-12-16T12:00:00Z"))],
            blocked: vec![],
        };
        assert!(incubator.fits(at("2026-12-16T11:00:00Z"), at("2026-12-16T13:00:00Z")));
        let full = Availability {
            capacity: 1,
            ..incubator
        };
        assert!(!full.fits(at("2026-12-16T11:00:00Z"), at("2026-12-16T13:00:00Z")));
    }

    #[test]
    fn hours_are_on_the_resources_own_clock() {
        // Berlin is UTC+1 in December: 09:00 local is 08:00 UTC.
        let setup = Availability {
            capacity: 1,
            hours: Some((chrono_tz::Europe::Berlin, weekdays_9_to_17())),
            taken: vec![],
            blocked: vec![],
        };
        assert!(setup.fits(at("2026-12-16T08:00:00Z"), at("2026-12-16T09:00:00Z")));
        assert!(!setup.fits(at("2026-12-16T07:30:00Z"), at("2026-12-16T08:30:00Z")));
        // Saturday is closed.
        assert!(!setup.fits(at("2026-12-19T10:00:00Z"), at("2026-12-19T11:00:00Z")));
    }

    #[test]
    fn a_skipped_wall_clock_time_moves_an_hour_later() {
        // Berlin skips 02:00-03:00 on 2027-03-28: 02:30 is read as 03:30 CEST (01:30 UTC).
        let day = NaiveDate::from_ymd_opt(2027, 3, 28).unwrap();
        let time = NaiveTime::from_hms_opt(2, 30, 0).unwrap();
        let at = local(&chrono_tz::Europe::Berlin, day, time);
        assert_eq!(at, Some(self::at("2027-03-28T01:30:00Z")));
    }

    #[test]
    fn the_first_free_time_skips_the_night_and_blocks() {
        let setup = Availability {
            capacity: 1,
            hours: Some((chrono_tz::UTC, weekdays_9_to_17())),
            taken: vec![],
            blocked: vec![(at("2026-12-17T09:00:00Z"), at("2026-12-17T12:00:00Z"))],
        };
        let from = at("2026-12-16T18:00:00Z");
        let mut candidates = vec![from];
        setup.candidates(from, &mut candidates);
        candidates.sort();
        let length = chrono::Duration::hours(2);
        let first = candidates.into_iter().find(|t| setup.fits(*t, *t + length));
        assert_eq!(first, Some(at("2026-12-17T12:00:00Z")));
    }
}
