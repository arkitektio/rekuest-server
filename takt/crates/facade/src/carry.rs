//! What a robot that moves things is handed (RFC-2): an action that takes a trajectory beside a
//! thing is called by a workflow with its names (`arm.carry(holder, to_stage)`: `holder`,
//! `bench.left` → `scope.stage`). The server binds them, holding the task while the route is not
//! usable. Moving is the robot's own business: it takes the thing's lock and says where the thing
//! is (`PLACEMENT`). A person has no code to say it, so for them the server does: the thing sets
//! off when they start, and is there when they are done.

use serde_json::{json, Map, Value};
use sqlx::{PgConnection, PgPool};

use crate::backend::{BackendError, BackendResult};
use crate::context::Context;
use crate::fit;
use crate::locks::{self, Want};
use crate::messages::PoseState;
use crate::persist::transitions::{insert_event, NewEvent};
use crate::persist::{run_after, After};
use crate::place_requires::{bindings_of, split, Found};
use crate::routes::{bind_now, ends, start, Bound, Unmet};
use crate::things::{put_in_slot, set_off, unsure_in};

pub const THING: &str = "@rekuest/thing";
pub const TRAJECTORY: &str = "@rekuest/trajectory";
const LABEL: &str = "@rekuest/label";

/// The arguments of an action that moves things: each thing, with the one label it must have if
/// the action says, and each route.
#[derive(Debug, PartialEq)]
pub struct Ports {
    pub things: Vec<(String, Option<String>)>,
    pub routes: Vec<String>,
}

/// `args` (an action's ports) as a mover's; `None` when it takes no trajectory.
pub fn ports(args: &Value) -> Option<Ports> {
    let of = |identifier: &'static str| {
        args.as_array()
            .into_iter()
            .flatten()
            .filter(move |p| p.get("identifier").and_then(Value::as_str) == Some(identifier))
    };
    let key = |port: &Value| {
        port.get("key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let label = |port: &Value| {
        port.get("requires")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|r| r.get("key").and_then(Value::as_str) == Some(LABEL))
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let routes: Vec<String> = of(TRAJECTORY).map(key).collect();
    (!routes.is_empty()).then(|| Ports {
        things: of(THING).map(|port| (key(port), label(port))).collect(),
        routes,
    })
}

fn part<'a>(args: &'a Map<String, Value>, port: &str, key: &str) -> Option<&'a str> {
    args.get(port)?.get(key)?.as_str()
}

/// The args of a move `dependency` of `parent` is asked for, its things bound (the workflow
/// named them by its own keys); the routes stay named until they can be used.
pub async fn asked(
    db: &PgPool,
    ports: &Ports,
    parent: Option<i64>,
    dependency: Option<&str>,
    args: &Map<String, Value>,
) -> BackendResult<Map<String, Value>> {
    let refuse = |why: String| Err(BackendError::Refused(why));
    let (Some(parent), Some(dependency)) = (parent, dependency.filter(|d| !d.is_empty())) else {
        return refuse("A thing is moved from a workflow, along one of its routes.".into());
    };
    let mut filled = args.clone();
    for route in &ports.routes {
        if args.get(route).is_none_or(Value::is_null) {
            continue;
        }
        let named = |key: &str| part(args, route, key).unwrap_or_default();
        let (mover, source, target) = (named("mover"), named("source"), named("target"));
        if split(source).is_none() || split(target).is_none() {
            return refuse(
                "It takes a route of the workflow itself (not one its thing is `moving` along)."
                    .into(),
            );
        }
        if mover != dependency {
            return refuse(format!(
                "The route {source} → {target} is {mover:?}'s, not {dependency:?}'s."
            ));
        }
        filled.insert(
            route.clone(),
            json!({"__identifier": TRAJECTORY, "mover": mover, "source": source, "target": target}),
        );
    }
    let bindings = bindings_of(db, parent).await?.unwrap_or_default();
    for (port, wanted) in &ports.things {
        let Some(value) = args.get(port).filter(|v| !v.is_null()) else {
            continue;
        };
        let key = value
            .as_str()
            .or_else(|| value.get("object")?.as_str())
            .unwrap_or_default();
        let Some(&thing) = bindings.agents.get(key) else {
            return refuse(format!("{key:?} is no thing bound in this run."));
        };
        let (name, kind, label): (String, String, Option<String>) = sqlx::query_as(
            "SELECT a.name, a.kind, t.label FROM facade_agent a
               LEFT JOIN facade_thing t ON t.agent_id = a.id WHERE a.id = $1",
        )
        .bind(thing)
        .fetch_one(db)
        .await?;
        if kind != "THING" {
            return refuse(format!("{key:?} is no thing: only things are moved."));
        }
        if wanted.is_some() && *wanted != label {
            return refuse(format!(
                "{name} is labelled {:?}; {dependency:?} moves only {:?}.",
                label.unwrap_or_default(),
                wanted.as_deref().unwrap_or_default()
            ));
        }
        filled.insert(
            port.clone(),
            json!({"__identifier": THING, "object": thing.to_string()}),
        );
    }
    Ok(filled)
}

/// The one thing and the one route of `args`, when there is no question which moves along which.
fn only(ports: &Ports, args: &Map<String, Value>) -> Option<(i64, String)> {
    let given: Vec<i64> = ports
        .things
        .iter()
        .filter_map(|(key, _)| part(args, key, "object")?.parse().ok())
        .collect();
    let routes: Vec<&String> = ports
        .routes
        .iter()
        .filter(|key| args.get(*key).is_some_and(|v| !v.is_null()))
        .collect();
    match (&given[..], &routes[..]) {
        ([thing], [route]) => Some((*thing, (*route).clone())),
        _ => None,
    }
}

/// The one thing a bound carry moves, and between which slots.
pub struct Way {
    pub thing: i64,
    /// The argument that is its route.
    pub route: String,
    pub source: i64,
    pub target: i64,
}

/// What a carry with these `args` moves where, once its route is bound; `action`: its ports.
pub fn way(action: &Value, args: &Value) -> Option<Way> {
    let args = args.as_object()?;
    let (thing, route) = only(&ports(action)?, args)?;
    let id = |key: &str| part(args, &route, key)?.parse::<i64>().ok();
    Some(Way {
        thing,
        source: id("source")?,
        target: id("target")?,
        route,
    })
}

/// Whether a route of `args` leaves its place open (`to_rack.free()`, `from_rack.of(holder)`):
/// it is picked in [`ready`] alone, so that no two moves get the same.
pub fn open_ended(ports: &Ports, args: &Map<String, Value>) -> bool {
    ports.routes.iter().any(|route| {
        ["source", "target"]
            .iter()
            .any(|key| part(args, route, key).is_some_and(|place| place.ends_with("[*]")))
    })
}

/// The routes `args` name, for `agent` to go along now. The agent called is the mover, whoever
/// the workflow planned: a person who took the move over carries by hand.
///
/// Where one thing goes along one route, it is there to be fetched and its place is free. A
/// person waits for whoever moves it, here; a robot does so itself, when it gets there.
pub async fn bind(
    db: &PgPool,
    ports: &Ports,
    parent: i64,
    agent: i64,
    args: &Map<String, Value>,
) -> Result<Result<Vec<(String, Bound)>, Unmet>, sqlx::Error> {
    let Some(bindings) = bindings_of(db, parent).await? else {
        return Ok(Err("The workflow it belongs to is gone.".into()));
    };
    let by_hand: bool = sqlx::query_scalar("SELECT kind = 'HUMAN' FROM facade_agent WHERE id = $1")
        .bind(agent)
        .fetch_one(db)
        .await?;
    let thing = only(ports, args).map(|(thing, _)| thing);
    let mut found = vec![];
    for route in &ports.routes {
        if args.get(route).is_none_or(Value::is_null) {
            continue;
        }
        let named = |key: &str| part(args, route, key).unwrap_or_default();
        let mut bindings = bindings.clone();
        bindings.agents.insert(named("mover").to_owned(), agent);
        let source = match start(db, &bindings, named("source"), thing).await? {
            Ok(source) => source,
            Err(unmet) => return Ok(Err(unmet)),
        };
        let targets = match ends(db, &bindings, named("target")).await? {
            Ok(targets) => targets,
            Err(unmet) => return Ok(Err(unmet)),
        };
        // The first place it can go; if none, what keeps it from the first.
        let (mut going, mut why) = (None, None);
        for target in &targets {
            match bind_now(db, &bindings, named("mover"), &source, target).await? {
                Err(unmet) => why = why.or(Some(unmet)),
                Ok(bound) => match thing {
                    Some(thing) if !by_hand => match misfit(db, thing, &bound.target).await? {
                        Some(unmet) => why = why.or(Some(unmet)),
                        None => going = Some(bound),
                    },
                    _ => going = Some(bound),
                },
            }
            if going.is_some() {
                break;
            }
        }
        match going {
            Some(bound) => found.push((route.clone(), bound)),
            None => return Ok(Err(why.unwrap_or_else(|| "It has nowhere to go.".into()))),
        }
    }
    if let (Some(thing), [(_, bound)]) = (thing, &found[..]) {
        let unmet = if by_hand {
            locks::in_the_way(db, parent, &bound.wants(thing)).await?
        } else {
            let mut conn = db.acquire().await?;
            match locks::misplaced(&mut conn, thing, Some(bound.source.id)).await? {
                Some(why) => Some(why),
                None => {
                    locks::taken(&mut conn, bound.target.owner, &bound.target.slot, &[thing])
                        .await?
                }
            }
        };
        if let Some(unmet) = unmet {
            return Ok(Err(unmet));
        }
    }
    Ok(Ok(found))
}

/// Why `thing` does not fit `slot`. A size nobody gave fits. Never asked of a person, who sees.
async fn misfit(db: &PgPool, thing: i64, slot: &Found) -> Result<Option<Unmet>, sqlx::Error> {
    let (name, extent, takes, tolerance): (String, Option<Value>, Option<Value>, Option<f64>) =
        sqlx::query_as(
            "SELECT a.name, a.extent, s.extent, s.seat_tolerance
               FROM facade_agent a, facade_slot s WHERE a.id = $1 AND s.id = $2",
        )
        .bind(thing)
        .bind(slot.id)
        .fetch_one(db)
        .await?;
    let (Some(size), Some(takes)) = (fit::box3(extent.as_ref()), fit::box3(takes.as_ref())) else {
        return Ok(None);
    };
    Ok(fit::misfit(size, Some(takes), tolerance).map(|why| {
        format!(
            "{name} ({}) does not fit {} ({}): {why}.",
            fit::millimeters(size),
            slot.name,
            fit::millimeters(takes)
        )
    }))
}

/// Put the bound routes into `args`: what the mover is handed.
pub fn fill(args: &mut Map<String, Value>, bound: &[(String, Bound)]) {
    for (key, bound) in bound {
        let mut trajectory = bound.trajectory();
        trajectory["__identifier"] = json!(TRAJECTORY);
        args.insert(key.clone(), trajectory);
    }
}

/// A move not handed over yet: its routes are still named.
struct Waiting {
    ports: Ports,
    parent: i64,
    agent: i64,
    args: Map<String, Value>,
}

async fn waiting(db: &PgPool, task: i64) -> Result<Option<Waiting>, sqlx::Error> {
    let row: Option<(Option<i64>, i64, Value, Value)> = sqlx::query_as(
        "SELECT t.parent_id, t.agent_id, t.args, ac.args
           FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id
          WHERE t.id = $1 AND t.is_done = false
            AND ac.args @> '[{\"identifier\": \"@rekuest/trajectory\"}]'",
    )
    .bind(task)
    .fetch_optional(db)
    .await?;
    let Some((Some(parent), agent, Value::Object(args), action)) = row else {
        return Ok(None);
    };
    let Some(ports) = ports(&action) else {
        return Ok(None);
    };
    let named = ports.routes.iter().any(|route| {
        args.get(route).is_some_and(|v| !v.is_null()) && part(&args, route, "handle").is_none()
    });
    Ok(named.then_some(Waiting {
        ports,
        parent,
        agent,
        args,
    }))
}

/// Whether `task` is a carry whose route is not bound yet: it cannot be sent as it is.
pub async fn is_waiting(db: &PgPool, task: i64) -> Result<bool, sqlx::Error> {
    Ok(waiting(db, task).await?.is_some())
}

/// Why `task`, if it is a carry, cannot set off now.
pub async fn unmet_for_task(db: &PgPool, task: i64) -> Result<Option<Unmet>, sqlx::Error> {
    Ok(match waiting(db, task).await? {
        Some(w) => bind(db, &w.ports, w.parent, w.agent, &w.args).await?.err(),
        None => None,
    })
}

/// Before `task` is handed over: bind its route, if it is a carry. What keeps it, if anything.
pub async fn ready(db: &PgPool, task: i64) -> Result<Option<Unmet>, sqlx::Error> {
    if waiting(db, task).await?.is_none() {
        return Ok(None);
    }
    // One at a time, so that a free place is given once.
    let mut tx = db.begin().await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext('rekuest:places'), a.organization_id::int4)
           FROM facade_task t JOIN facade_agent a ON a.id = t.agent_id WHERE t.id = $1",
    )
    .bind(task)
    .execute(&mut *tx)
    .await?;
    let Some(mut w) = waiting(db, task).await? else {
        return Ok(None); // bound meanwhile
    };
    let bound = match bind(db, &w.ports, w.parent, w.agent, &w.args).await? {
        Ok(bound) => bound,
        Err(unmet) => return Ok(Some(unmet)),
    };
    fill(&mut w.args, &bound);
    // `args_hash` stays the call's: a resend names the same route.
    sqlx::query("UPDATE facade_task SET args = $2 WHERE id = $1 AND is_done = false")
        .bind(task)
        .bind(Value::Object(w.args))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(None)
}

/// `task` became `kind`, in the same transaction. A thing it was moving when it ended without
/// saying where it left it, or still had in its own hand (a gripper) when it failed: nobody is
/// sure. A person's move is told for them.
pub async fn follow(
    conn: &mut PgConnection,
    task: i64,
    kind: &str,
    done: bool,
) -> Result<(), sqlx::Error> {
    if kind == "STARTED" {
        return by_hand(conn, task).await;
    }
    if !done {
        return Ok(());
    }
    for (thing, target, person) in left(conn, task, kind != "COMPLETED").await? {
        if let (true, true, Some(target)) = (person, kind == "COMPLETED", target) {
            match put_in_slot(conn, thing, target, Some(task)).await? {
                Ok(()) => continue,
                Err(why) => {
                    tracing::warn!(task, thing, "a carried thing could not be placed: {why}")
                }
            }
        }
        unsure_in(conn, thing, task).await?;
    }
    Ok(())
}

/// What `task` was moving and never said where it left, with where it goes and whether a person
/// moves it; `failed`: also what is still in its own hand.
pub async fn left(
    conn: &mut PgConnection,
    task: i64,
    failed: bool,
) -> Result<Vec<(i64, Option<i64>, bool)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.agent_id, p.moving_to_id, a.kind = 'HUMAN' FROM facade_placement p
           JOIN facade_task t ON t.id = p.state_task_id JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.id = $1
            AND (p.state = 'MOVING'
              OR ($2 AND p.state = 'PLACED' AND p.on_id = t.agent_id
                  AND EXISTS (SELECT 1 FROM facade_lock l
                               WHERE l.agent_id = p.agent_id AND l.key = $3 AND l.hold_by_id = t.id)))",
    )
    .bind(task)
    .bind(failed)
    .bind(locks::MOVING)
    .fetch_all(conn)
    .await
}

/// A person started their move: the thing sets off, theirs alone to move until they are done.
async fn by_hand(conn: &mut PgConnection, task: i64) -> Result<(), sqlx::Error> {
    let row: Option<(Value, Value)> = sqlx::query_as(
        "SELECT t.args, ac.args FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id
           JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.id = $1 AND a.kind = 'HUMAN'
            AND ac.args @> '[{\"identifier\": \"@rekuest/trajectory\"}]'",
    )
    .bind(task)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(Way {
        thing,
        source,
        target,
        ..
    }) = row.and_then(|(args, action)| way(&action, &args))
    else {
        return Ok(());
    };
    let slots: Vec<(i64, String)> =
        sqlx::query_as("SELECT agent_id, name FROM facade_slot WHERE id IN ($1, $2)")
            .bind(source)
            .bind(target)
            .fetch_all(&mut *conn)
            .await?;
    if slots.len() < 2 {
        return Ok(());
    }
    // Who watches a person's move sees the task itself: nothing to tell beside it.
    let mut wants = vec![Want::moving(thing, Some(source))];
    wants.extend(slots.iter().map(|(owner, name)| Want::slot(*owner, name)));
    let moved = match locks::take_now(conn, task, "by hand", wants, &mut vec![]).await? {
        Ok(()) => set_off(conn, thing, Some(source), target, Some(task)).await?,
        Err(why) => Err(why),
    };
    if let Err(why) = moved {
        tracing::warn!(task, thing, "a carried thing could not be followed: {why}");
    }
    Ok(())
}

/// `PLACEMENT`: where `task` of `agent` says a thing is, in a slot by id or one of its own
/// (`self.gripper`). Only whoever has the thing's `moving` lock and that slot's says so: one whose
/// lock was broken since is too late. `Err`: why not.
pub async fn placed(
    ctx: &Context,
    agent: i64,
    task: &str,
    thing: &str,
    state: PoseState,
    slot: Option<&str>,
) -> Result<Result<(), String>, sqlx::Error> {
    let refuse = |why: &str| Ok(Err(why.to_owned()));
    let own: Option<i64> =
        sqlx::query_scalar("SELECT id FROM facade_task WHERE id = $1 AND agent_id = $2")
            .bind(task.parse::<i64>().unwrap_or_default())
            .bind(agent)
            .fetch_optional(&ctx.db)
            .await?;
    let (Some(task), Ok(thing)) = (own, thing.parse::<i64>()) else {
        return refuse("It says so of no thing and task of its own.");
    };
    let slot: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, agent_id, name FROM facade_slot WHERE id = $1 OR (agent_id = $2 AND name = $3)",
    )
    .bind(slot.and_then(|s| s.parse::<i64>().ok()))
    .bind(agent)
    .bind(slot.and_then(locks::own_slot))
    .fetch_optional(&ctx.db)
    .await?;
    let mut tx = ctx.db.begin().await?;
    if !locks::has(&mut tx, task, thing, locks::MOVING).await? {
        return refuse("The task does not have the thing's `moving` lock (any more).");
    }
    if let Some((_, owner, name)) = &slot {
        if !locks::has(&mut tx, task, *owner, &Want::slot(*owner, name).key).await? {
            return refuse("The task does not have that slot's lock.");
        }
    }
    let slot = slot.map(|(id, ..)| id);
    let outcome = match (state, slot) {
        (PoseState::Unsure, _) => {
            unsure_in(&mut tx, thing, task).await?;
            Ok(())
        }
        (_, None) => Err("Where to?".into()),
        (PoseState::Moving, Some(slot)) => {
            let from = locks::taken_from(&mut tx, task, thing).await?;
            set_off(&mut tx, thing, from, slot, Some(task)).await?
        }
        (PoseState::Placed, Some(slot)) => put_in_slot(&mut tx, thing, slot, Some(task)).await?,
    };
    if outcome.is_ok() {
        tx.commit().await?;
        run_after(ctx, vec![After::AgentSaved(thing)]).await;
    }
    Ok(outcome)
}

/// A robot that was handed a route and never moved anything along it: the server cannot know
/// where the thing is, and says so on the task.
pub async fn flag_unmoved(ctx: &Context, task: i64) -> Result<(), sqlx::Error> {
    let unmoved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id
                          JOIN facade_agent a ON a.id = t.agent_id
                         WHERE t.id = $1 AND a.kind <> 'HUMAN'
                           AND ac.args @> '[{\"identifier\": \"@rekuest/trajectory\"}]'
                           AND ac.args @> '[{\"identifier\": \"@rekuest/thing\"}]'
                           AND NOT EXISTS (SELECT 1 FROM facade_placement p WHERE p.state_task_id = t.id))",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await?;
    if !unmoved {
        return Ok(());
    }
    let event = NewEvent {
        level: Some("WARN".into()),
        ..NewEvent::default()
    }
    .with_message(Some(
        "It was handed a route and moved nothing along it (`with route.moving(thing)`): where \
         the thing is now is as it was said before."
            .into(),
    ));
    let event = insert_event(&ctx.db, task, "LOG", &event).await?;
    crate::signals::task_event_created(ctx, event).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_takes_a_trajectory_moves_things() {
        let thing = json!({"key": "plate", "identifier": THING,
            "requires": [{"key": LABEL, "operator": "EQUALS", "value": "plate"}]});
        let route = json!({"key": "route", "identifier": TRAJECTORY});
        let found = ports(&json!([thing, {"key": "speed"}, route])).unwrap();
        assert_eq!(found.things, [("plate".into(), Some("plate".into()))]);
        assert_eq!(found.routes, ["route"]);
        assert_eq!(ports(&json!([thing])), None);

        let (plate, way) = (
            json!({"object": "7"}),
            json!({"source": "1", "target": "2"}),
        );
        let args = json!({"plate": plate, "route": way});
        assert_eq!(
            only(&found, args.as_object().unwrap()),
            Some((7, "route".into()))
        );
        let two = ports(&json!([thing, {"key": "lid", "identifier": THING}, route])).unwrap();
        let args = json!({"plate": plate, "lid": plate, "route": way});
        assert_eq!(only(&two, args.as_object().unwrap()), None);
    }
}
