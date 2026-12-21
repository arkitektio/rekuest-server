//! Locks across agents (RFC-2, Part 6c).
//!
//! A task asks for locks by name (`REQUEST_LOCKS`) and has all of them or none. A thing's
//! `moving` and a slot (`slot:<name>`, on its owner) are granted here; any other lock is its
//! agent's, which is asked (`REQUEST_LOCK`) and answers with `LOCK`. What a task above has, a
//! task runs under: one the server grants it borrows, and the others under that task wait until
//! it goes back. A lock goes when its task lets it go, or once every task under it was reported
//! ended by its agent: never by time, never because the server gave up on a task.
//!
//! What is in the way (a full slot, a thing that is not in its place) a person or the slot's owner
//! clears: the task waits with that said, and has nobody else's locks meanwhile.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

use crate::backend::{BackendError, BackendResult};
use crate::caller_context::CallerContext;
use crate::consumers::agent_queue::{self, NewCommand};
use crate::context::Context;
use crate::messages::{HeldLock, LockRef, ToAgent, FEATURE_LOCKS};
use crate::persist::transitions::{insert_event, NewEvent};
use crate::persist::{run_after, After};
use crate::place_requires::{bindings_of, name_of};

/// Who may move a thing, and say where it is.
pub const MOVING: &str = "moving";
const SLOT: &str = "slot:";
const MAX_DEPTH: i32 = 16;

/// One lock a request wants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Want {
    pub agent: i64,
    pub key: String,
    /// The agent's own to give: it is asked, the others are granted here.
    #[serde(default)]
    pub own: bool,
    /// Its agent was asked.
    #[serde(default)]
    pub asked: bool,
    /// For a thing: the slot it must be in to set off.
    #[serde(default)]
    pub from: Option<i64>,
}

impl Want {
    pub fn moving(thing: i64, from: Option<i64>) -> Self {
        Self {
            agent: thing,
            key: MOVING.into(),
            own: false,
            asked: false,
            from,
        }
    }

    /// A lock of `agent`'s own.
    fn of(agent: i64, key: String) -> Self {
        Self {
            agent,
            key,
            own: true,
            asked: false,
            from: None,
        }
    }

    pub fn slot(owner: i64, name: &str) -> Self {
        Self {
            agent: owner,
            key: format!("{SLOT}{name}"),
            own: false,
            asked: false,
            from: None,
        }
    }
}

/// A lock somebody else has.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Busy {
    agent: String,
    key: String,
    held_by: Option<String>,
}

enum Step {
    Granted,
    Waits(Vec<Busy>),
    /// Nobody has them, but things are not as they must be: why, for who can see to it.
    Unmet(String),
    Never(String),
}

#[derive(sqlx::FromRow)]
struct Request {
    id: i64,
    task_id: i64,
    request: String,
    answer: bool,
    wants: sqlx::types::Json<Vec<Want>>,
}

const REQUEST: &str = "r.id, r.task_id, r.request, r.answer, r.wants";

/// One grant at a time in an organization: what is free is read and taken in one go.
async fn guard(conn: &mut PgConnection, task: i64) -> Result<i64, sqlx::Error> {
    let organization: i64 = sqlx::query_scalar(
        "SELECT a.organization_id FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id WHERE t.id = $1",
    )
    .bind(task)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('rekuest:locks'), $1::int4)")
        .bind(organization as i32)
        .execute(&mut *conn)
        .await?;
    Ok(organization)
}

/// `task` and those that called it, the nearest first: what they have, it runs under.
async fn line(conn: &mut PgConnection, task: i64) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE up(id, depth) AS (
             SELECT $1::bigint, 0
             UNION ALL SELECT t.parent_id, up.depth + 1 FROM up JOIN facade_task t ON t.id = up.id
              WHERE t.parent_id IS NOT NULL AND up.depth < 100)
         SELECT id FROM up ORDER BY depth",
    )
    .bind(task)
    .fetch_all(conn)
    .await
}

/// A thing and the things on it (`down`), or what it stands on.
async fn stack(conn: &mut PgConnection, agent: i64, down: bool) -> Result<Vec<i64>, sqlx::Error> {
    let step = if down {
        "SELECT p.agent_id, s.depth + 1 FROM s JOIN facade_placement p ON p.on_id = s.agent WHERE s.depth < $2"
    } else {
        "SELECT p.on_id, s.depth + 1 FROM s JOIN facade_placement p ON p.agent_id = s.agent WHERE p.on_id IS NOT NULL AND s.depth < $2"
    };
    sqlx::query_scalar(&format!(
        "WITH RECURSIVE s(agent, depth) AS (SELECT $1::bigint, 0 UNION {step})
         SELECT DISTINCT s.agent FROM s JOIN facade_agent a ON a.id = s.agent WHERE a.kind = 'THING'"
    ))
    .bind(agent)
    .bind(MAX_DEPTH)
    .fetch_all(conn)
    .await
}

type Held = (i64, String, Option<i64>);

fn busy(rows: Vec<Held>) -> Vec<Busy> {
    rows.into_iter()
        .map(|(agent, key, holder)| Busy {
            agent: agent.to_string(),
            key,
            held_by: holder.map(|h| h.to_string()),
        })
        .collect()
}

/// What taking one of the server's locks needs: its rows, who has one of them, or what is in the
/// way. `going` is the task that is at it already, if any: what it has, it
/// is in the middle of using. What one above it has says nothing of where things are.
async fn needs(
    conn: &mut PgConnection,
    want: &Want,
    going: Option<i64>,
    mine: &[i64],
    moved: &[i64],
) -> Result<Result<Vec<(i64, String)>, Step>, sqlx::Error> {
    let already: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_lock WHERE agent_id = $1 AND key = $2 AND hold_by_id = $3)",
    )
    .bind(want.agent)
    .bind(&want.key)
    .bind(going)
    .fetch_one(&mut *conn)
    .await?;
    let Some(name) = want.key.strip_prefix(SLOT) else {
        // What stands on it moves with it, and nothing is being put into it.
        let things = stack(conn, want.agent, true).await?;
        let held: Vec<Held> = sqlx::query_as(
            "SELECT agent_id, key, hold_by_id FROM facade_lock
              WHERE agent_id = ANY($1) AND (key = $2 OR key LIKE 'slot:%')
                AND hold_by_id IS NOT NULL AND NOT hold_by_id = ANY($3)",
        )
        .bind(&things)
        .bind(MOVING)
        .bind(mine)
        .fetch_all(&mut *conn)
        .await?;
        if !held.is_empty() {
            return Ok(Err(Step::Waits(busy(held))));
        }
        if !already {
            if let Some(why) = misplaced(conn, want.agent, want.from).await? {
                return Ok(Err(Step::Unmet(why)));
            }
        }
        return Ok(Ok(things.into_iter().map(|t| (t, MOVING.into())).collect()));
    };
    let carriers = stack(conn, want.agent, false).await?;
    let held: Vec<Held> = sqlx::query_as(
        "SELECT agent_id, key, hold_by_id FROM facade_lock
          WHERE ((agent_id = $1 AND key = $2) OR (agent_id = ANY($3) AND key = $4))
            AND hold_by_id IS NOT NULL AND NOT hold_by_id = ANY($5)",
    )
    .bind(want.agent)
    .bind(&want.key)
    .bind(&carriers)
    .bind(MOVING)
    .bind(mine)
    .fetch_all(&mut *conn)
    .await?;
    if !held.is_empty() {
        return Ok(Err(Step::Waits(busy(held))));
    }
    if !already {
        if let Some(why) = unusable(conn, want.agent, name, moved).await? {
            return Ok(Err(Step::Unmet(why)));
        }
    }
    Ok(Ok(vec![(want.agent, want.key.clone())]))
}

/// Why nobody could put something in, or take it out of, `owner`'s `slot` now.
async fn unusable(
    conn: &mut PgConnection,
    owner: i64,
    slot: &str,
    moved: &[i64],
) -> Result<Option<String>, sqlx::Error> {
    let owner_name = name(conn, owner).await?;
    let placed: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM facade_placement WHERE agent_id = $1)")
            .bind(owner)
            .fetch_one(&mut *conn)
            .await?;
    // Nothing could be said to be in it.
    if !placed {
        return Ok(Some(format!(
            "{owner_name} is in no room yet: place it first."
        )));
    }
    if let Some(why) = taken(conn, owner, slot, moved).await? {
        return Ok(Some(why));
    }
    crate::routes::away(conn, owner, slot, &format!("{owner_name}.{slot}")).await
}

/// Why a thing cannot set off: nobody is sure where it is, or it is not in the slot `from`.
/// One never placed is taken to be where the route starts.
pub async fn misplaced(
    conn: &mut PgConnection,
    thing: i64,
    from: Option<i64>,
) -> Result<Option<String>, sqlx::Error> {
    let at: Option<(String, Option<i64>, String)> = sqlx::query_as(
        "SELECT p.state, p.slot_id, a.name FROM facade_placement p JOIN facade_agent a ON a.id = p.agent_id
          WHERE p.agent_id = $1 LIMIT 1",
    )
    .bind(thing)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((state, slot, name)) = at else {
        return Ok(None);
    };
    if state == "MOVING" {
        return Ok(Some(format!("{name} is on its way.")));
    }
    if state != "PLACED" {
        return Ok(Some(format!(
            "It is unsure where {name} is: say where it is first."
        )));
    }
    let Some(from) = from.filter(|from| Some(*from) != slot) else {
        return Ok(None);
    };
    let wanted: Option<String> = sqlx::query_scalar(
        "SELECT a.name || '.' || s.name FROM facade_slot s JOIN facade_agent a ON a.id = s.agent_id WHERE s.id = $1",
    )
    .bind(from)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(Some(format!(
        "{name} is not in {}: put it there.",
        wanted.unwrap_or_else(|| "its slot".into())
    )))
}

/// What already is in a slot, other than what is being moved.
pub async fn taken(
    conn: &mut PgConnection,
    owner: i64,
    slot: &str,
    moved: &[i64],
) -> Result<Option<String>, sqlx::Error> {
    let there: Option<(String, String)> = sqlx::query_as(
        "SELECT o.name, a.name FROM facade_placement p
           JOIN facade_slot s ON s.id = p.slot_id
           JOIN facade_agent o ON o.id = s.agent_id
           JOIN facade_agent a ON a.id = p.agent_id
          WHERE s.agent_id = $1 AND s.name = $2 AND NOT p.agent_id = ANY($3) LIMIT 1",
    )
    .bind(owner)
    .bind(slot)
    .bind(moved)
    .fetch_optional(conn)
    .await?;
    Ok(there.map(|(owner, thing)| format!("Clear {owner}.{slot}: {thing} is in it.")))
}

/// Take the server's locks of `wants` for `task`, all or none.
async fn take(
    conn: &mut PgConnection,
    task: i64,
    request: i64,
    wants: &[Want],
) -> Result<Step, sqlx::Error> {
    let mine = line(conn, task).await?;
    let moved = moved_by(wants);
    let (mut rows, mut waits) = (vec![], vec![]);
    for want in wants.iter().filter(|w| !w.own) {
        match needs(conn, want, Some(task), &mine, &moved).await? {
            Ok(found) => rows.extend(found),
            Err(Step::Waits(held)) => waits.extend(held),
            Err(other) => return Ok(other),
        }
    }
    if !waits.is_empty() {
        return Ok(Step::Waits(waits));
    }
    for (agent, key) in rows {
        // What a task above has is borrowed, and goes back with the request ([`hand_over`]).
        sqlx::query(
            "INSERT INTO facade_lock (agent_id, key, hold_by_id, request_id) VALUES ($1, $2, $3, $4)
             ON CONFLICT (agent_id, key) DO UPDATE
                SET hold_by_id = EXCLUDED.hold_by_id, request_id = EXCLUDED.request_id, updated_at = now()
              WHERE facade_lock.hold_by_id IS NULL OR facade_lock.hold_by_id = ANY($5)",
        )
        .bind(agent)
        .bind(key)
        .bind(task)
        .bind(request)
        .bind(&mine[1..])
        .execute(&mut *conn)
        .await?;
    }
    Ok(Step::Granted)
}

/// What is in the way of a request, whoever has the locks.
async fn obstacle(
    conn: &mut PgConnection,
    request: &Request,
    mine: &[i64],
) -> Result<Option<String>, sqlx::Error> {
    let moved = moved_by(&request.wants);
    for want in request.wants.iter().filter(|w| !w.own) {
        if let Err(Step::Unmet(why)) =
            needs(conn, want, Some(request.task_id), mine, &moved).await?
        {
            return Ok(Some(why));
        }
    }
    Ok(None)
}

/// The things `wants` are to move.
fn moved_by(wants: &[Want]) -> Vec<i64> {
    let moving = wants.iter().filter(|w| w.key == MOVING);
    moving.map(|w| w.agent).collect()
}

/// Give back the agents' own locks a request has before it has them all: while it waits for
/// things to change, their agents may be what changes them. It asks again after.
async fn give_back(
    conn: &mut PgConnection,
    request: &mut Request,
    after: &mut Vec<After>,
) -> Result<(), sqlx::Error> {
    for want in request.wants.iter_mut().filter(|w| w.own && w.asked) {
        let had = sqlx::query(
            "UPDATE facade_lock SET request_id = NULL, updated_at = now()
              WHERE agent_id = $1 AND key = $2 AND request_id = $3",
        )
        .bind(want.agent)
        .bind(&want.key)
        .bind(request.id)
        .execute(&mut *conn)
        .await?;
        if had.rows_affected() == 0 {
            continue; // on its way here: given back once it is
        }
        want.asked = false;
        let unlock = ToAgent::RequestUnlock {
            key: want.key.clone(),
            task: request.task_id.to_string(),
        };
        command(conn, after, want.agent, unlock).await?;
    }
    sqlx::query("UPDATE facade_lockrequest SET wants = $2 WHERE id = $1")
        .bind(request.id)
        .bind(&request.wants)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Take a request as far as it goes: first the agents' own locks, one after the other in one
/// order, then the server's together. What is in the way is looked at first, and again once the
/// agents' are had: a stage stays at its pose only from then on.
async fn advance(
    conn: &mut PgConnection,
    request: &mut Request,
    after: &mut Vec<After>,
) -> Result<bool, sqlx::Error> {
    let task = request.task_id;
    let mine = line(conn, task).await?;
    request
        .wants
        .sort_by(|a, b| (a.agent, &a.key).cmp(&(b.agent, &b.key)));
    if let Some(why) = obstacle(conn, request, &mine).await? {
        give_back(conn, request, after).await?;
        waiting(conn, task, &[], Some(why), after).await?;
        return Ok(false);
    }
    let mut step = Step::Granted;
    for at in 0..request.wants.len() {
        let want = request.wants[at].clone();
        if !want.own {
            continue;
        }
        let holder: Option<(Option<i64>, bool)> = sqlx::query_as(
            "SELECT hold_by_id, request_id IS NOT NULL FROM facade_lock WHERE agent_id = $1 AND key = $2",
        )
        .bind(want.agent)
        .bind(&want.key)
        .fetch_optional(&mut *conn)
        .await?;
        let (holder, given) = holder.unwrap_or_default();
        // One without its request is on its way back: asked for again, it comes after that.
        if given && holder.is_some_and(|holder| mine.contains(&holder)) {
            continue;
        }
        if !want.asked {
            if !lends(&mut *conn, want.agent).await? {
                step = Step::Never(format!(
                    "{} lends no locks: its app is older than that.",
                    name(conn, want.agent).await?
                ));
                break;
            }
            command(
                conn,
                after,
                want.agent,
                ToAgent::RequestLock {
                    key: want.key.clone(),
                    task: task.to_string(),
                },
            )
            .await?;
            request.wants[at].asked = true;
            sqlx::query("UPDATE facade_lockrequest SET wants = $2 WHERE id = $1")
                .bind(request.id)
                .bind(&request.wants)
                .execute(&mut *conn)
                .await?;
        }
        step = Step::Waits(busy(vec![(want.agent, want.key, holder)]));
        break;
    }
    if matches!(step, Step::Granted) {
        step = take(conn, task, request.id, &request.wants).await?;
    }
    match step {
        Step::Waits(held) => {
            waiting(conn, task, &held, None, after).await?;
            return Ok(false);
        }
        Step::Unmet(why) => {
            waiting(conn, task, &[], Some(why), after).await?;
            return Ok(false);
        }
        Step::Granted => {
            sqlx::query("UPDATE facade_lockrequest SET granted_at = now() WHERE id = $1")
                .bind(request.id)
                .execute(&mut *conn)
                .await?;
            for agent in request.wants.iter().map(|w| w.agent) {
                after.push(After::AgentSaved(agent));
            }
            respond(conn, after, request, None).await?;
        }
        Step::Never(why) => {
            respond(conn, after, request, Some(why)).await?;
            drop_request(conn, request, after).await?;
        }
    }
    not_waiting(conn, task, after).await?;
    Ok(true)
}

async fn name(conn: &mut PgConnection, agent: i64) -> Result<String, sqlx::Error> {
    Ok(
        sqlx::query_scalar("SELECT name FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_optional(conn)
            .await?
            .unwrap_or_else(|| format!("agent {agent}")),
    )
}

/// Whether an agent gives its locks to others when asked ([`FEATURE_LOCKS`]).
pub async fn lends(db: impl sqlx::PgExecutor<'_>, agent: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_agent WHERE id = $1 AND features @> $2)",
    )
    .bind(agent)
    .bind(json!([FEATURE_LOCKS]))
    .fetch_one(db)
    .await
}

async fn command(
    conn: &mut PgConnection,
    after: &mut Vec<After>,
    agent: i64,
    message: ToAgent,
) -> Result<(), sqlx::Error> {
    let command = NewCommand::of(crate::transport::frame_text(message));
    agent_queue::push(&mut *conn, agent, &command).await?;
    after.push(After::Wake(agent));
    Ok(())
}

async fn respond(
    conn: &mut PgConnection,
    after: &mut Vec<After>,
    request: &Request,
    error: Option<String>,
) -> Result<(), sqlx::Error> {
    if !request.answer {
        return Ok(());
    }
    let agent: i64 = sqlx::query_scalar("SELECT agent_id FROM facade_task WHERE id = $1")
        .bind(request.task_id)
        .fetch_one(&mut *conn)
        .await?;
    command(
        conn,
        after,
        agent,
        ToAgent::LocksResponse {
            request: request.request.clone(),
            task: request.task_id.to_string(),
            error,
        },
    )
    .await
}

/// What another request needs as well goes to that one: of the same task (a robot gives the
/// source slot back and keeps the thing), or of the nearest one above, which it borrowed from.
async fn hand_over(
    conn: &mut PgConnection,
    request: &Request,
) -> Result<HashSet<(i64, String)>, sqlx::Error> {
    let mine = line(conn, request.task_id).await?;
    let others: Vec<Request> = sqlx::query_as(&format!(
        "SELECT {REQUEST} FROM facade_lockrequest r
          WHERE r.task_id = ANY($1) AND r.id <> $2 AND r.granted_at IS NOT NULL
          ORDER BY array_position($1, r.task_id), r.id"
    ))
    .bind(&mine)
    .bind(request.id)
    .fetch_all(&mut *conn)
    .await?;
    let mut kept = HashSet::new();
    for mut other in others {
        let above = other.task_id != request.task_id;
        for at in 0..other.wants.len() {
            let want = other.wants[at].clone();
            // An agent's own is never borrowed: that agent knows who has it.
            if above && want.own {
                continue;
            }
            let agents = match !want.own && want.key == MOVING {
                true => stack(conn, want.agent, true).await?,
                false => vec![want.agent],
            };
            let moved = sqlx::query(
                "UPDATE facade_lock SET request_id = $2, hold_by_id = $5, updated_at = now()
                  WHERE request_id = $1 AND key = $3 AND agent_id = ANY($4)",
            )
            .bind(request.id)
            .bind(other.id)
            .bind(&want.key)
            .bind(&agents)
            .bind(other.task_id)
            .execute(&mut *conn)
            .await?;
            if moved.rows_affected() > 0 {
                kept.insert((want.agent, want.key));
                other.wants[at].asked = want.own;
            }
        }
        if above {
            continue;
        }
        sqlx::query("UPDATE facade_lockrequest SET wants = $2 WHERE id = $1")
            .bind(other.id)
            .bind(&other.wants)
            .execute(&mut *conn)
            .await?;
    }
    Ok(kept)
}

/// Let go of a request's locks: the server's are free now, an agent's once it says so.
async fn drop_request(
    conn: &mut PgConnection,
    request: &Request,
    after: &mut Vec<After>,
) -> Result<(), sqlx::Error> {
    let kept = hand_over(conn, request).await?;
    let freed: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM facade_lock l USING facade_agent a
          WHERE l.request_id = $1 AND a.id = l.agent_id
            AND (l.key LIKE 'slot:%' OR (l.key = $2 AND a.kind = 'THING'))
         RETURNING l.agent_id",
    )
    .bind(request.id)
    .bind(MOVING)
    .fetch_all(&mut *conn)
    .await?;
    after.extend(freed.into_iter().map(After::AgentSaved));
    let back = |w: &&Want| w.own && w.asked && !kept.contains(&(w.agent, w.key.clone()));
    for want in request.wants.iter().filter(back) {
        command(
            conn,
            after,
            want.agent,
            ToAgent::RequestUnlock {
                key: want.key.clone(),
                task: request.task_id.to_string(),
            },
        )
        .await?;
    }
    sqlx::query("DELETE FROM facade_lockrequest WHERE id = $1")
        .bind(request.id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Take every waiting request of an organization as far as it goes, the oldest first.
async fn sweep(
    conn: &mut PgConnection,
    organization: i64,
    after: &mut Vec<After>,
) -> Result<(), sqlx::Error> {
    let waiting: Vec<Request> = sqlx::query_as(&format!(
        "SELECT {REQUEST} FROM facade_lockrequest r
           JOIN facade_task t ON t.id = r.task_id JOIN facade_agent a ON a.id = t.agent_id
          WHERE r.granted_at IS NULL AND t.is_done = false AND a.organization_id = $1 ORDER BY r.id"
    ))
    .bind(organization)
    .fetch_all(&mut *conn)
    .await?;
    for mut request in waiting {
        advance(conn, &mut request, after).await?;
    }
    Ok(())
}

// -- asking ------------------------------------------------------------------------------------

/// The things and the routes (`source`, `target`) a task was handed, wherever in its args.
fn handed(args: &Value, things: &mut HashSet<i64>, routes: &mut Vec<(i64, i64)>) {
    let id = |value: Option<&Value>| value.and_then(Value::as_str).and_then(|s| s.parse().ok());
    match args {
        Value::Object(map) => {
            match map.get("__identifier").and_then(Value::as_str) {
                Some(crate::carry::THING) => things.extend(id(map.get("object"))),
                Some(crate::carry::TRAJECTORY) => {
                    if let (Some(source), Some(target)) =
                        (id(map.get("source")), id(map.get("target")))
                    {
                        routes.push((source, target));
                    }
                }
                _ => {}
            }
            map.values().for_each(|v| handed(v, things, routes));
        }
        Value::Array(items) => items.iter().for_each(|v| handed(v, things, routes)),
        _ => {}
    }
}

/// The slot of the agent itself a name like `self.gripper` means.
pub fn own_slot(slot: &str) -> Option<&str> {
    slot.strip_prefix("self.")
}

/// Where a move that asks for `slots` starts: the source of the route it was handed.
fn start_of(slots: &[i64], routes: &[(i64, i64)]) -> Option<i64> {
    slots.iter().find_map(|slot| {
        let starts = routes.iter().find(|(source, _)| source == slot);
        let ends = routes.iter().find(|(_, target)| target == slot);
        starts.or(ends).map(|(source, _)| *source)
    })
}

/// What `refs` name for `task` of `by`: its dependencies' locks, the things it was handed, the
/// slots of its routes, and slots of `by` itself. Nothing else is its to ask for.
async fn resolve(
    db: &PgPool,
    by: i64,
    task: i64,
    args: &Value,
    refs: &[LockRef],
) -> Result<Result<Vec<Want>, String>, sqlx::Error> {
    let (mut things, mut routes) = (HashSet::new(), vec![]);
    handed(args, &mut things, &mut routes);
    let slots: Vec<i64> = refs
        .iter()
        .filter_map(|r| r.slot.as_deref()?.parse().ok())
        .collect();
    let from = start_of(&slots, &routes);
    let mut wants: Vec<Want> = vec![];
    for asked in refs {
        let want = match (
            asked.dependency.as_deref(),
            asked.agent.as_deref(),
            asked.slot.as_deref(),
        ) {
            (Some(dependency), None, None) => {
                let asked_key = asked.key.clone().unwrap_or_default();
                let bindings = bindings_of(db, task).await?.unwrap_or_default();
                let Some(agent) = bindings.agents.get(dependency).copied() else {
                    return Ok(Err(format!("{dependency:?} is not bound in this run.")));
                };
                // The lock by the name the binding gives it; a thing's own `moving` is never renamed.
                let key = match asked_key.as_str() {
                    MOVING => asked_key.clone(),
                    name => bindings.lock_of(dependency, agent, name),
                };
                let thing: bool =
                    sqlx::query_scalar("SELECT kind = 'THING' FROM facade_agent WHERE id = $1")
                        .bind(agent)
                        .fetch_one(db)
                        .await?;
                if thing && key == MOVING {
                    Want::moving(agent, None)
                } else {
                    if let Some(why) = has_no(db, agent, &key).await? {
                        return Ok(Err(why));
                    }
                    Want::of(agent, key)
                }
            }
            (None, Some(agent), None) => match agent.parse::<i64>() {
                Ok(agent) if things.contains(&agent) && asked.key.as_deref() == Some(MOVING) => {
                    Want::moving(agent, from)
                }
                _ => return Ok(Err("A task locks only things it was handed.".into())),
            },
            (None, None, Some(slot)) => {
                let id: i64 = slot.parse().unwrap_or_default();
                let own = own_slot(slot);
                if own.is_none() && !routes.iter().any(|(s, t)| *s == id || *t == id) {
                    return Ok(Err(
                        "A task locks only its route's slots, and its own.".into()
                    ));
                }
                let found: Option<(i64, String, Value)> = sqlx::query_as(
                    "SELECT agent_id, name, COALESCE(locks, '[]') FROM facade_slot
                      WHERE id = $1 OR (agent_id = $2 AND name = $3)",
                )
                .bind(id)
                .bind(by)
                .bind(own)
                .fetch_optional(db)
                .await?;
                let Some((owner, name, locks)) = found else {
                    return Ok(Err(match own {
                        Some(own) => format!("It has no slot {own:?}."),
                        None => "A slot of its route is gone.".into(),
                    }));
                };
                // Whoever reaches into it needs these of its owner, who has them by itself.
                let locks: Vec<String> = serde_json::from_value(locks).unwrap_or_default();
                for key in locks {
                    if uses(db, task, owner, &key).await? {
                        continue;
                    }
                    if let Some(why) = has_no(db, owner, &key).await? {
                        return Ok(Err(why));
                    }
                    add(&mut wants, Want::of(owner, key));
                }
                Want::slot(owner, &name)
            }
            _ => {
                return Ok(Err(
                    "A lock is a dependency's, an agent's, or a slot.".into()
                ))
            }
        };
        add(&mut wants, want);
    }
    if wants.is_empty() {
        return Ok(Err("It asks for no lock.".into()));
    }
    Ok(Ok(wants))
}

fn add(wants: &mut Vec<Want>, want: Want) {
    let same = |w: &Want| (w.agent, &w.key) == (want.agent, &want.key);
    if !wants.iter().any(same) {
        wants.push(want);
    }
}

/// Whether `task` runs on `agent` itself, or under a task of its that uses its lock `key`: that
/// agent need not be asked.
async fn uses(db: &PgPool, task: i64, agent: i64, key: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.acquire().await?;
    let mine = line(&mut conn, task).await?;
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_task t WHERE t.id = ANY($1) AND t.agent_id = $2
            AND (t.id = $3 OR EXISTS (
                SELECT 1 FROM facade_implementation_required_locks r JOIN facade_lock l ON l.id = r.lock_id
                 WHERE r.implementation_id = t.implementation_id AND l.key = $4)))",
    )
    .bind(&mine)
    .bind(agent)
    .bind(task)
    .bind(key)
    .fetch_one(&mut *conn)
    .await
}

/// Why `agent` cannot lend its lock `key`: it declares none of that name, or it lends none.
pub async fn has_no(db: &PgPool, agent: i64, key: &str) -> Result<Option<String>, sqlx::Error> {
    let there: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_lock WHERE agent_id = $1 AND key = $2 AND key NOT LIKE 'slot:%')",
    )
    .bind(agent)
    .bind(key)
    .fetch_one(db)
    .await?;
    if !there {
        return Ok(Some(format!(
            "{} has no lock {key:?}.",
            name_of(db, agent).await?
        )));
    }
    if !lends(db, agent).await? {
        return Ok(Some(format!(
            "{} lends no locks: its app is older than that.",
            name_of(db, agent).await?
        )));
    }
    Ok(None)
}

/// `REQUEST_LOCKS`: `task` of `agent` asks; the answer is a command, now or when it has them.
pub async fn asked(
    ctx: &Context,
    agent: i64,
    request: &str,
    task: &str,
    refs: &[LockRef],
) -> Result<(), sqlx::Error> {
    let row: Option<(i64, Value)> = match task.parse::<i64>() {
        Ok(id) => sqlx::query_as(
            "SELECT id, args FROM facade_task WHERE id = $1 AND agent_id = $2 AND is_done = false",
        )
        .bind(id)
        .bind(agent)
        .fetch_optional(&ctx.db)
        .await?,
        Err(_) => None,
    };
    let wants = match &row {
        Some((id, args)) => resolve(&ctx.db, agent, *id, args, refs).await?,
        None => Err("The task is over: it can lock nothing.".into()),
    };
    let mut tx = ctx.db.begin().await?;
    let mut after = vec![];
    match (row, wants) {
        (Some((task, _)), Ok(wants)) => {
            guard(&mut tx, task).await?;
            if let Some(mut asked) = insert(&mut tx, task, request, true, wants).await? {
                if adopt(&mut tx, &mut asked).await? {
                    respond(&mut tx, &mut after, &asked, None).await?;
                } else {
                    advance(&mut tx, &mut asked, &mut after).await?;
                }
            }
        }
        (_, refused) => {
            let error = refused.err();
            tracing::info!(agent, task, "REQUEST_LOCKS refused: {error:?}");
            let answer = ToAgent::LocksResponse {
                request: request.to_owned(),
                task: task.to_owned(),
                error,
            };
            command(&mut tx, &mut after, agent, answer).await?;
        }
    }
    tx.commit().await?;
    run_after(ctx, after).await;
    Ok(())
}

/// The new request, or `None` when it was made before (a resend).
async fn insert(
    conn: &mut PgConnection,
    task: i64,
    request: &str,
    answer: bool,
    wants: Vec<Want>,
) -> Result<Option<Request>, sqlx::Error> {
    sqlx::query_as(&format!(
        "INSERT INTO facade_lockrequest AS r (task_id, request, answer, wants) VALUES ($1, $2, $3, $4)
         ON CONFLICT (task_id, request) DO NOTHING RETURNING {REQUEST}"
    ))
    .bind(task)
    .bind(request)
    .bind(answer)
    .bind(sqlx::types::Json(wants))
    .fetch_optional(conn)
    .await
}

/// A workflow was sent again to be resumed: the process that asked is gone, its locks are not.
/// The resumed run asks for each again, and has it ([`adopt`]).
pub async fn resumed(conn: &mut PgConnection, task: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE facade_lockrequest SET answer = false WHERE task_id = $1")
        .bind(task)
        .execute(conn)
        .await?;
    Ok(())
}

/// Let `request` stand for the one its dead process made; whether that had its locks. (One of
/// them may be borrowed just now: it comes back to this request.)
async fn adopt(conn: &mut PgConnection, request: &mut Request) -> Result<bool, sqlx::Error> {
    let names = |wants: &[Want]| -> HashSet<(i64, String)> {
        wants.iter().map(|w| (w.agent, w.key.clone())).collect()
    };
    let earlier: Vec<Request> = sqlx::query_as(&format!(
        "SELECT {REQUEST} FROM facade_lockrequest r
          WHERE r.task_id = $1 AND r.id <> $2 AND r.answer = false ORDER BY r.id"
    ))
    .bind(request.task_id)
    .bind(request.id)
    .fetch_all(&mut *conn)
    .await?;
    let Some(old) = earlier
        .into_iter()
        .find(|old| names(&old.wants) == names(&request.wants))
    else {
        return Ok(false);
    };
    request.wants = old.wants;
    sqlx::query("UPDATE facade_lock SET request_id = $2 WHERE request_id = $1")
        .bind(old.id)
        .bind(request.id)
        .execute(&mut *conn)
        .await?;
    let had: bool = sqlx::query_scalar(
        "UPDATE facade_lockrequest SET wants = $2,
                granted_at = (SELECT granted_at FROM facade_lockrequest WHERE id = $3)
          WHERE id = $1 RETURNING granted_at IS NOT NULL",
    )
    .bind(request.id)
    .bind(&request.wants)
    .bind(old.id)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM facade_lockrequest WHERE id = $1")
        .bind(old.id)
        .execute(&mut *conn)
        .await?;
    Ok(had)
}

/// `REQUEST_UNLOCK`: `task` needs what it asked for in `request` no more.
pub async fn released(
    ctx: &Context,
    agent: i64,
    task: &str,
    request: &str,
) -> Result<(), sqlx::Error> {
    let Ok(task) = task.parse::<i64>() else {
        return Ok(());
    };
    let own: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_task WHERE id = $1 AND agent_id = $2)",
    )
    .bind(task)
    .bind(agent)
    .fetch_one(&ctx.db)
    .await?;
    if !own {
        return Ok(());
    }
    let mut tx = ctx.db.begin().await?;
    let mut after = vec![];
    release_in(&mut tx, task, request, &mut after).await?;
    tx.commit().await?;
    run_after(ctx, after).await;
    Ok(())
}

/// [`released`] inside a transaction of the caller's.
pub async fn release_in(
    conn: &mut PgConnection,
    task: i64,
    request: &str,
    after: &mut Vec<After>,
) -> Result<(), sqlx::Error> {
    let organization = guard(conn, task).await?;
    let found: Option<Request> = sqlx::query_as(&format!(
        "SELECT {REQUEST} FROM facade_lockrequest r WHERE r.task_id = $1 AND r.request = $2"
    ))
    .bind(task)
    .bind(request)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(found) = found {
        drop_request(conn, &found, after).await?;
        not_waiting(conn, task, after).await?;
        sweep(conn, organization, after).await?;
    }
    Ok(())
}

/// Take the server's locks for `task` now or say what is in the way (a person's move): nothing
/// waits in a queue for these, their task is held instead.
pub async fn take_now(
    conn: &mut PgConnection,
    task: i64,
    request: &str,
    wants: Vec<Want>,
    after: &mut Vec<After>,
) -> Result<Result<(), String>, sqlx::Error> {
    guard(conn, task).await?;
    let Some(asked) = insert(conn, task, request, false, wants).await? else {
        return Ok(Ok(()));
    };
    let step = take(conn, task, asked.id, &asked.wants).await?;
    let why = match step {
        Step::Granted => {
            sqlx::query("UPDATE facade_lockrequest SET granted_at = now() WHERE id = $1")
                .bind(asked.id)
                .execute(&mut *conn)
                .await?;
            after.extend(asked.wants.iter().map(|w| After::AgentSaved(w.agent)));
            return Ok(Ok(()));
        }
        Step::Waits(held) => said(conn, &held).await?,
        Step::Unmet(why) | Step::Never(why) => why,
    };
    sqlx::query("DELETE FROM facade_lockrequest WHERE id = $1")
        .bind(asked.id)
        .execute(&mut *conn)
        .await?;
    Ok(Err(why))
}

/// What keeps a task called by `parent` from having the server's `wants` now, if anything.
pub async fn in_the_way(
    db: &PgPool,
    parent: i64,
    wants: &[Want],
) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.acquire().await?;
    let mine = line(&mut conn, parent).await?;
    let moved = moved_by(wants);
    for want in wants {
        match needs(&mut conn, want, None, &mine, &moved).await? {
            Ok(_) | Err(Step::Granted) => {}
            Err(Step::Waits(held)) => return Ok(Some(said(&mut conn, &held).await?)),
            Err(Step::Unmet(why) | Step::Never(why)) => return Ok(Some(why)),
        }
    }
    Ok(None)
}

/// [`in_the_way`], for who only says where a thing is: whoever has it or its new place, not
/// where it was. A person may say so of one a workflow keeps while nobody is moving it.
pub async fn held_by_others(
    db: &PgPool,
    task: i64,
    wants: &[Want],
) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.acquire().await?;
    let mut mine = line(&mut conn, task).await?;
    if mine.len() == 1 {
        let kept: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT t.id FROM facade_lock l JOIN facade_task t ON t.id = l.hold_by_id
               JOIN facade_implementation i ON i.id = t.implementation_id
              WHERE i.execution = 'WORKFLOW' AND l.key = $1",
        )
        .bind(MOVING)
        .fetch_all(&mut *conn)
        .await?;
        mine.extend(kept);
    }
    for want in wants {
        if let Err(Step::Waits(held)) = needs(&mut conn, want, None, &mine, &[]).await? {
            return Ok(Some(said(&mut conn, &held).await?));
        }
    }
    Ok(None)
}

/// Whether `task` has the lock `key` of `agent`, or runs under one that does.
pub async fn has(
    conn: &mut PgConnection,
    task: i64,
    agent: i64,
    key: &str,
) -> Result<bool, sqlx::Error> {
    let mine = line(conn, task).await?;
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_lock WHERE agent_id = $1 AND key = $2 AND hold_by_id = ANY($3))",
    )
    .bind(agent)
    .bind(key)
    .bind(&mine)
    .fetch_one(conn)
    .await
}

/// "holder 3 is in use by Carry (task 981)."
async fn said(conn: &mut PgConnection, held: &[Busy]) -> Result<String, sqlx::Error> {
    let mut parts = vec![];
    for lock in held {
        let owner = name(conn, lock.agent.parse().unwrap_or_default()).await?;
        let holder: Option<i64> = lock.held_by.as_deref().and_then(|h| h.parse().ok());
        let by: Option<String> = sqlx::query_scalar(
            "SELECT ac.name FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id WHERE t.id = $1",
        )
        .bind(holder)
        .fetch_optional(&mut *conn)
        .await?;
        let by = match (by, holder) {
            (Some(by), Some(holder)) => format!("{by} (task {holder})"),
            _ => "another task".into(),
        };
        parts.push(match lock.key.strip_prefix(SLOT) {
            _ if lock.key == MOVING => format!("{owner} is in use by {by}."),
            Some(slot) => format!("{owner}.{slot} is kept for {by}."),
            None => format!("{owner}'s {} is in use by {by}.", lock.key),
        });
    }
    parts.dedup();
    Ok(parts.join(" "))
}

// -- waiting -----------------------------------------------------------------------------------

/// `task` waits for `held`, or for what is in the way (`why`): shown, and checked for a circle.
async fn waiting(
    conn: &mut PgConnection,
    task: i64,
    held: &[Busy],
    why: Option<String>,
    after: &mut Vec<After>,
) -> Result<(), sqlx::Error> {
    let before: Option<Value> =
        sqlx::query_scalar("SELECT waiting_for FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    let circle = circle(conn, task, held).await?;
    let mut now = json!({"locks": held});
    if let Some(why) = why {
        now["why"] = json!(why);
    }
    if let Some(circle) = &circle {
        now["circle"] = json!(circle.iter().map(i64::to_string).collect::<Vec<_>>());
    }
    if before.as_ref() == Some(&now) {
        return Ok(());
    }
    sqlx::query(
        "UPDATE facade_task SET waiting_for = $2, revision = revision + 1, updated_at = now() WHERE id = $1",
    )
    .bind(task)
    .bind(&now)
    .execute(&mut *conn)
    .await?;
    after.push(After::TaskSaved(task));
    let known = before.is_some_and(|b| b.get("circle").is_some());
    if let (Some(circle), false) = (circle, known) {
        for other in &circle {
            let event = NewEvent {
                level: Some("WARN".into()),
                value: Some(json!({"circle": now["circle"]})),
                ..NewEvent::default()
            }
            .with_message(Some(
                "These tasks wait for each other and none can go on: stop one of them.".into(),
            ));
            after.push(After::Event(
                insert_event(&mut *conn, *other, "LOG", &event).await?,
            ));
        }
    }
    Ok(())
}

async fn not_waiting(
    conn: &mut PgConnection,
    task: i64,
    after: &mut Vec<After>,
) -> Result<(), sqlx::Error> {
    let cleared = sqlx::query(
        "UPDATE facade_task SET waiting_for = NULL, revision = revision + 1, updated_at = now()
          WHERE id = $1 AND waiting_for IS NOT NULL",
    )
    .bind(task)
    .execute(&mut *conn)
    .await?;
    if cleared.rows_affected() > 0 {
        after.push(After::TaskSaved(task));
    }
    Ok(())
}

/// The tasks that wait for each other, if what `task` now waits for cannot end before it does:
/// a holder that called it, or that has a task below it waiting for such a one.
async fn circle(
    conn: &mut PgConnection,
    task: i64,
    held: &[Busy],
) -> Result<Option<Vec<i64>>, sqlx::Error> {
    let mine = line(conn, task).await?;
    let mut seen: HashSet<i64> = HashSet::new();
    // Each with the waiting tasks that lead to it.
    let mut next: Vec<(i64, Vec<i64>)> = vec![];
    for lock in held {
        for holder in holders(conn, lock).await? {
            next.push((holder, vec![task]));
        }
    }
    while let Some((holder, path)) = next.pop() {
        if mine.contains(&holder) {
            return Ok(Some(path));
        }
        if !seen.insert(holder) || seen.len() > 200 {
            continue;
        }
        let below: Vec<(i64, Value)> = sqlx::query_as(
            "WITH RECURSIVE down(id) AS (
                 SELECT $1::bigint UNION SELECT t.id FROM down JOIN facade_task t ON t.parent_id = down.id)
             SELECT t.id, t.waiting_for FROM down JOIN facade_task t ON t.id = down.id
              WHERE t.is_done = false AND t.waiting_for IS NOT NULL",
        )
        .bind(holder)
        .fetch_all(&mut *conn)
        .await?;
        for (waits, what) in below {
            let locks: Vec<Busy> = what["locks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| Busy {
                    agent: l["agent"].as_str().unwrap_or_default().to_owned(),
                    key: l["key"].as_str().unwrap_or_default().to_owned(),
                    held_by: l["held_by"].as_str().map(str::to_owned),
                })
                .collect();
            for lock in &locks {
                for holder in holders(conn, lock).await? {
                    next.push((holder, [&path[..], &[waits]].concat()));
                }
            }
        }
    }
    Ok(None)
}

/// Who has a lock: as recorded, or, as an agent reports no use of its own, the running tasks of
/// that agent that need it and do not wait themselves.
async fn holders(conn: &mut PgConnection, lock: &Busy) -> Result<Vec<i64>, sqlx::Error> {
    if let Some(holder) = lock.held_by.as_deref().and_then(|h| h.parse().ok()) {
        return Ok(vec![holder]);
    }
    sqlx::query_scalar(
        "SELECT t.id FROM facade_task t
           JOIN facade_implementation_required_locks r ON r.implementation_id = t.implementation_id
           JOIN facade_lock l ON l.id = r.lock_id
          WHERE l.agent_id = $1 AND l.key = $2 AND t.agent_id = $1 AND t.is_done = false
            AND t.picked_up_at IS NOT NULL
            AND NOT COALESCE(t.waiting_for -> 'locks' @> $3, false)",
    )
    .bind(lock.agent.parse::<i64>().unwrap_or_default())
    .bind(&lock.key)
    .bind(json!([{"agent": lock.agent, "key": lock.key}]))
    .fetch_all(conn)
    .await
}

/// `WAITING`: a task waits for a lock of its own agent, or no more.
pub async fn reported_waiting(
    ctx: &Context,
    agent: i64,
    task: &str,
    lock: Option<&str>,
    held_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    let open: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_task WHERE id = $1 AND agent_id = $2 AND is_done = false",
    )
    .bind(task.parse::<i64>().unwrap_or_default())
    .bind(agent)
    .fetch_optional(&ctx.db)
    .await?;
    let Some(task) = open else { return Ok(()) };
    let mut tx = ctx.db.begin().await?;
    let mut after = vec![];
    guard(&mut tx, task).await?;
    match lock {
        Some(key) => {
            let held = [Busy {
                agent: agent.to_string(),
                key: key.to_owned(),
                held_by: held_by.map(str::to_owned),
            }];
            waiting(&mut tx, task, &held, None, &mut after).await?;
        }
        None => not_waiting(&mut tx, task, &mut after).await?,
    }
    tx.commit().await?;
    run_after(ctx, after).await;
    Ok(())
}

// -- an agent's answers ------------------------------------------------------------------------

/// `LOCK`: the agent gave its lock to `task`, another agent's. (Said of a task of its own, by an
/// older agent: only kept, to be shown.)
pub async fn given(ctx: &Context, agent: i64, key: &str, task: i64) -> Result<(), sqlx::Error> {
    let runs_on: Option<i64> = sqlx::query_scalar("SELECT agent_id FROM facade_task WHERE id = $1")
        .bind(task)
        .fetch_optional(&ctx.db)
        .await?;
    let Some(runs_on) = runs_on else {
        tracing::warn!(agent, key, task, "a lock of an unknown task: ignored");
        return Ok(());
    };
    let mut tx = ctx.db.begin().await?;
    let mut after = vec![After::AgentSaved(agent)];
    guard(&mut tx, task).await?;
    let asked: Option<Request> = if runs_on == agent {
        None
    } else {
        sqlx::query_as(&format!(
            "SELECT {REQUEST} FROM facade_lockrequest r
              WHERE r.task_id = $1 AND r.wants @> $2 ORDER BY r.id LIMIT 1"
        ))
        .bind(task)
        .bind(json!([{"agent": agent, "key": key, "asked": true}]))
        .fetch_optional(&mut *tx)
        .await?
    };
    sqlx::query(
        "INSERT INTO facade_lock (agent_id, key, hold_by_id, request_id) VALUES ($1, $2, $3, $4)
         ON CONFLICT (agent_id, key) DO UPDATE
            SET hold_by_id = EXCLUDED.hold_by_id, request_id = EXCLUDED.request_id, updated_at = now()",
    )
    .bind(agent)
    .bind(key)
    .bind(task)
    .bind(asked.as_ref().map(|r| r.id))
    .execute(&mut *tx)
    .await?;
    if let Some(mut asked) = asked {
        advance(&mut tx, &mut asked, &mut after).await?;
    }
    tx.commit().await?;
    run_after(ctx, after).await;
    Ok(())
}

/// `UNLOCK`: the agent has its lock back from `task`.
pub async fn taken_back(
    ctx: &Context,
    agent: i64,
    key: &str,
    task: Option<i64>,
) -> Result<(), sqlx::Error> {
    let freed = sqlx::query(
        "UPDATE facade_lock SET hold_by_id = NULL, request_id = NULL, updated_at = now()
          WHERE agent_id = $1 AND key = $2 AND hold_by_id IS NOT NULL
            AND ($3::bigint IS NULL OR hold_by_id = $3)",
    )
    .bind(agent)
    .bind(key)
    .bind(task)
    .execute(&ctx.db)
    .await?;
    if freed.rows_affected() > 0 {
        run_after(ctx, vec![After::AgentSaved(agent)]).await;
    }
    Ok(())
}

/// A new process of `agent` took over: what its predecessor said of its own tasks is void, and
/// it is asked again for what it had not given yet.
pub async fn new_process(ctx: &Context, agent: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE facade_lock SET hold_by_id = NULL, updated_at = now()
          WHERE agent_id = $1 AND hold_by_id IS NOT NULL AND request_id IS NULL",
    )
    .bind(agent)
    .execute(&ctx.db)
    .await?;
    let open: Vec<(i64, String)> = sqlx::query_as(
        "SELECT r.task_id, w ->> 'key' FROM facade_lockrequest r
           CROSS JOIN LATERAL jsonb_array_elements(r.wants) w
           LEFT JOIN facade_lock l ON l.agent_id = $1 AND l.key = w ->> 'key' AND l.hold_by_id = r.task_id
          WHERE r.granted_at IS NULL AND l.id IS NULL
            AND w @> jsonb_build_object('agent', $1::bigint, 'own', true, 'asked', true)
          ORDER BY r.id",
    )
    .bind(agent)
    .fetch_all(&ctx.db)
    .await?;
    let mut conn = ctx.db.acquire().await?;
    for (task, key) in open {
        let task = task.to_string();
        // Sent once it is connected: no wake needed.
        command(
            &mut conn,
            &mut vec![],
            agent,
            ToAgent::RequestLock { key, task },
        )
        .await?;
    }
    Ok(())
}

/// Which of its locks `agent` has given away (`INIT`).
pub async fn lent(db: &PgPool, agent: i64) -> Result<Vec<HeldLock>, sqlx::Error> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT l.key, l.hold_by_id FROM facade_lock l
           JOIN facade_lockrequest r ON r.id = l.request_id
          WHERE l.agent_id = $1 AND l.hold_by_id IS NOT NULL
            AND r.wants @> jsonb_build_array(jsonb_build_object('agent', $1::bigint, 'key', l.key, 'own', true))
          ORDER BY l.key",
    )
    .bind(agent)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(held).collect())
}

fn held((key, task): (String, i64)) -> HeldLock {
    HeldLock {
        key,
        task: task.to_string(),
    }
}

/// The locks of `agent` that a task called by `parent` runs under (its `ASSIGN`).
pub async fn under(
    db: impl sqlx::PgExecutor<'_>,
    parent: Option<i64>,
    agent: i64,
) -> Result<Vec<HeldLock>, sqlx::Error> {
    let Some(parent) = parent else {
        return Ok(vec![]);
    };
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "WITH RECURSIVE up(id) AS (
             SELECT $1::bigint
             UNION SELECT t.parent_id FROM up JOIN facade_task t ON t.id = up.id WHERE t.parent_id IS NOT NULL)
         SELECT l.key, l.hold_by_id FROM facade_lock l JOIN up ON up.id = l.hold_by_id
          WHERE l.agent_id = $2 AND l.request_id IS NOT NULL ORDER BY l.key",
    )
    .bind(parent)
    .bind(agent)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(held).collect())
}

// -- ending ------------------------------------------------------------------------------------

/// The server ended `task` by itself: whether it stopped, only its agent or a person knows. A
/// workflow moves nothing itself, so it has nothing to stop.
pub async fn ended_unconfirmed(conn: &mut PgConnection, task: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE facade_task t SET end_unconfirmed = true
           FROM facade_agent a, facade_implementation i
          WHERE t.id = $1 AND a.id = t.agent_id AND i.id = t.implementation_id
            AND a.kind = 'WEBSOCKET' AND i.execution IS DISTINCT FROM 'WORKFLOW'
            AND t.picked_up_at IS NOT NULL",
    )
    .bind(task)
    .execute(conn)
    .await?;
    Ok(())
}

/// Its agent says that `task` stopped, after the server had ended it.
pub async fn stopped(ctx: &Context, task: i64) -> Result<(), sqlx::Error> {
    let said = sqlx::query(
        "UPDATE facade_task SET end_unconfirmed = false, revision = revision + 1, updated_at = now()
          WHERE id = $1 AND end_unconfirmed",
    )
    .bind(task)
    .execute(&ctx.db)
    .await?;
    if said.rows_affected() > 0 {
        settle(ctx).await?;
    }
    Ok(())
}

/// Free what tasks that are over still have (or a move that failed halfway: [`crate::halfway`]), once nothing runs under it any more.
pub async fn settle(ctx: &Context) -> Result<usize, sqlx::Error> {
    let over: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT r.task_id FROM facade_lockrequest r JOIN facade_task t ON t.id = r.task_id
          WHERE t.is_done OR (t.latest_event_kind = 'HELD' AND t.dispatch_attempts = 0)",
    )
    .fetch_all(&ctx.db)
    .await?;
    let mut settled = 0;
    for task in over {
        let mut tx = ctx.db.begin().await?;
        let mut after = vec![];
        let organization = guard(&mut tx, task).await?;
        let quiet = still_running(&mut tx, task).await?.is_empty();
        let requests: Vec<Request> = sqlx::query_as(&format!(
            "SELECT {REQUEST} FROM facade_lockrequest r
              WHERE r.task_id = $1 AND ($2 OR r.granted_at IS NULL) ORDER BY r.id"
        ))
        .bind(task)
        .bind(quiet)
        .fetch_all(&mut *tx)
        .await?;
        for request in &requests {
            drop_request(&mut tx, request, &mut after).await?;
        }
        if !requests.is_empty() {
            settled += 1;
            not_waiting(&mut tx, task, &mut after).await?;
            sweep(&mut tx, organization, &mut after).await?;
        }
        tx.commit().await?;
        run_after(ctx, after).await;
    }
    Ok(settled)
}

/// Look again at what is in the way of those that wait for that (a placement changed, or a state
/// did): a request whose way is clear goes on.
pub async fn look_again(ctx: &Context) -> Result<usize, sqlx::Error> {
    let waiting: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT min(t.id), count(*) FROM facade_lockrequest r
           JOIN facade_task t ON t.id = r.task_id JOIN facade_agent a ON a.id = t.agent_id
          WHERE r.granted_at IS NULL AND t.is_done = false AND t.waiting_for ? 'why'
          GROUP BY a.organization_id",
    )
    .fetch_all(&ctx.db)
    .await?;
    let mut waited = 0;
    for (task, count) in waiting {
        let mut tx = ctx.db.begin().await?;
        let mut after = vec![];
        let organization = guard(&mut tx, task).await?;
        sweep(&mut tx, organization, &mut after).await?;
        tx.commit().await?;
        run_after(ctx, after).await;
        waited += count as usize;
    }
    Ok(waited)
}

/// The tasks at or below `task` that run, or that nobody confirmed have stopped.
async fn still_running(conn: &mut PgConnection, task: i64) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE down(id) AS (
             SELECT $1::bigint UNION SELECT t.id FROM down JOIN facade_task t ON t.parent_id = down.id)
         SELECT t.id FROM down JOIN facade_task t ON t.id = down.id
          WHERE t.end_unconfirmed OR (t.is_done = false AND t.dispatch_attempts > 0)",
    )
    .bind(task)
    .fetch_all(conn)
    .await
}

/// The holder, whether it is over, whose run it is, whether it was asked for, the organization.
type HeldRow = (i64, bool, Option<i64>, bool, Option<i64>);

/// A person breaks a lock: its task is stopped first, and the lock goes once it ended. With
/// `confirmed` (nothing moves any more), also where an agent never said so. The holder.
pub async fn break_lock(
    ctx: &Context,
    principal: &CallerContext,
    lock: i64,
    confirmed: bool,
) -> BackendResult<i64> {
    let refuse = |why: &str| Err(BackendError::Refused(why.into()));
    let row: Option<HeldRow> = sqlx::query_as(
        "SELECT t.id, t.is_done, rc.user_id, l.request_id IS NOT NULL, a.organization_id
           FROM facade_lock l
           JOIN facade_agent a ON a.id = l.agent_id
           JOIN facade_task t ON t.id = l.hold_by_id
           LEFT JOIN facade_task r ON r.id = COALESCE(t.root_id, t.id)
           LEFT JOIN facade_caller rc ON rc.id = r.caller_id
          WHERE l.id = $1",
    )
    .bind(lock)
    .fetch_optional(&ctx.db)
    .await?;
    let Some((holder, done, user, asked, _)) =
        row.filter(|r| r.4.is_some() && r.4 == principal.organization)
    else {
        return refuse("Nobody has that lock.");
    };
    if user != Some(principal.user) && !crate::backend::coordinates(principal) {
        return Err(BackendError::Forbidden(
            "Only the user whose run has the lock, or a coordinator, may break it.".into(),
        ));
    }
    if !asked {
        return refuse("The agent uses its own lock: stop that task instead.");
    }
    if !done {
        crate::backend::interrupt(ctx, &holder.to_string(), None).await?;
        return Ok(holder);
    }
    let mut conn = ctx.db.acquire().await?;
    let running = still_running(&mut conn, holder).await?;
    let open: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM facade_task WHERE id = ANY($1) AND is_done = false")
            .bind(&running)
            .fetch_all(&mut *conn)
            .await?;
    drop(conn);
    if !open.is_empty() {
        for task in open {
            crate::backend::interrupt(ctx, &task.to_string(), None).await?;
        }
        return Ok(holder);
    }
    if !running.is_empty() && !confirmed {
        return refuse(
            "Its agent has not said that it stopped. Look, and confirm that nothing moves.",
        );
    }
    sqlx::query(
        "UPDATE facade_task SET end_unconfirmed = false, revision = revision + 1, updated_at = now() WHERE id = ANY($1)",
    )
    .bind(&running)
    .execute(&ctx.db)
    .await?;
    settle(ctx).await?;
    Ok(holder)
}

/// Where `task` takes `thing` from, as its request found it: one never placed sets off there.
pub async fn taken_from(
    conn: &mut PgConnection,
    task: i64,
    thing: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (w ->> 'from')::bigint FROM facade_lockrequest r
           CROSS JOIN LATERAL jsonb_array_elements(r.wants) w
          WHERE r.task_id = $1 AND r.granted_at IS NOT NULL AND w ->> 'from' IS NOT NULL
            AND w @> jsonb_build_object('agent', $2::bigint, 'key', $3::text)
          ORDER BY r.id LIMIT 1",
    )
    .bind(task)
    .bind(thing)
    .bind(MOVING)
    .fetch_optional(conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_is_handed_the_things_and_routes_in_its_args() {
        let args = json!({
            "thing": {"__identifier": "@rekuest/thing", "object": "12"},
            "route": {"__identifier": "@rekuest/trajectory", "source": "3", "target": "7"},
            "many": [{"__identifier": "@rekuest/thing", "object": "13"}],
            "image": {"__identifier": "@mikro/arraydataset", "object": "14"},
        });
        let (mut things, mut routes) = (HashSet::new(), vec![]);
        handed(&args, &mut things, &mut routes);
        assert_eq!((things, routes), (HashSet::from([12, 13]), vec![(3, 7)]));
        // A swap's slots are the one route's source and the other's target.
        let swap = [(3, 7), (7, 3)];
        assert_eq!(start_of(&[3, 7], &swap), Some(3));
        assert_eq!(start_of(&[7, 3], &swap), Some(7));
        assert_eq!(start_of(&[7], &[(3, 7)]), Some(3));
    }
}
