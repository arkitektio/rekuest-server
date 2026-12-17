//! Carrying a thing (RFC-2): an action that takes one `@rekuest/thing` and one
//! `@rekuest/trajectory` is a whole move. A workflow calls it with its names (`arm.carry(holder,
//! to_stage)`: `holder`, `bench.left` → `scope.stage`); the server binds them, holding the task
//! while the route is not usable, and the thing is where the task says: on the way once it
//! started, in the target slot when it completed, unsure when it ended any other way.

use serde_json::{json, Map, Value};
use sqlx::{PgConnection, PgPool};

use crate::backend::{BackendError, BackendResult};
use crate::place_requires::{bindings_of, split};
use crate::routes::{bind_now, Bound, Unmet};
use crate::things::{put_in_slot, set_off};

const THING: &str = "@rekuest/thing";
pub const TRAJECTORY: &str = "@rekuest/trajectory";
const LABEL: &str = "@rekuest/label";

/// The two arguments of an action that carries.
#[derive(Debug, PartialEq)]
pub struct Ports {
    pub thing: String,
    pub route: String,
    /// The one label of things it carries, if it says.
    label: Option<String>,
}

/// `args` (an action's ports) as a carry's; `None` when the action does not carry. `Err`: it
/// takes a trajectory but not exactly one thing.
pub fn ports(args: &Value) -> Result<Option<Ports>, String> {
    let of = |identifier: &str| -> Vec<&Value> {
        args.as_array()
            .into_iter()
            .flatten()
            .filter(|p| p.get("identifier").and_then(Value::as_str) == Some(identifier))
            .collect()
    };
    let (things, routes) = (of(THING), of(TRAJECTORY));
    if routes.is_empty() {
        return Ok(None);
    }
    let ([thing], [route]) = (&things[..], &routes[..]) else {
        return Err("An action carries one thing along one trajectory.".into());
    };
    let key = |port: &Value| {
        port.get("key")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let label = thing
        .get("requires")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|r| r.get("key").and_then(Value::as_str) == Some(LABEL))
        .and_then(|r| r.get("value"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(Some(Ports {
        thing: key(thing),
        route: key(route),
        label,
    }))
}

fn part<'a>(args: &'a Map<String, Value>, port: &str, key: &str) -> Option<&'a str> {
    args.get(port)?.get(key)?.as_str()
}

/// The args of a carry `dependency` of `parent` is asked for, its thing bound (the workflow
/// named it by its own key); the route stays named until it can be used.
pub async fn asked(
    db: &PgPool,
    ports: &Ports,
    parent: Option<i64>,
    dependency: Option<&str>,
    args: &Map<String, Value>,
) -> BackendResult<Map<String, Value>> {
    let refuse = |why: String| Err(BackendError::Refused(why));
    let named = |key: &str| part(args, &ports.route, key).unwrap_or_default();
    let (mover, source, target) = (named("mover"), named("source"), named("target"));
    let (Some(parent), Some(dependency)) = (parent, dependency.filter(|d| !d.is_empty())) else {
        return refuse("A thing is carried from a workflow, along one of its routes.".into());
    };
    if split(source).is_none() || split(target).is_none() {
        return refuse(
            "A carry takes a route of the workflow itself (not one its thing is `moving` along)."
                .into(),
        );
    }
    if mover != dependency {
        return refuse(format!(
            "The route {source} → {target} is {mover:?}'s, not {dependency:?}'s."
        ));
    }
    let key = args
        .get(&ports.thing)
        .and_then(|v| v.as_str().or_else(|| v.get("object")?.as_str()))
        .unwrap_or_default();
    let bound = bindings_of(db, parent)
        .await?
        .and_then(|b| b.agents.get(key).copied());
    let Some(thing) = bound else {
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
        return refuse(format!("{key:?} is no thing: only things are carried."));
    }
    if ports.label.is_some() && ports.label != label {
        return refuse(format!(
            "{name} is labelled {:?}; {dependency:?} carries only {:?}.",
            label.unwrap_or_default(),
            ports.label.as_deref().unwrap_or_default()
        ));
    }
    let mut args = args.clone();
    args.insert(
        ports.thing.clone(),
        json!({"__identifier": THING, "object": thing.to_string()}),
    );
    args.insert(
        ports.route.clone(),
        json!({"__identifier": TRAJECTORY, "mover": mover, "source": source, "target": target}),
    );
    Ok(args)
}

/// The route `args` name, for `agent` to carry along now. The agent called is the mover,
/// whoever the workflow planned: a person who took the move over carries by hand.
pub async fn bind(
    db: &PgPool,
    ports: &Ports,
    parent: i64,
    agent: i64,
    args: &Map<String, Value>,
) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    let named = |key: &str| part(args, &ports.route, key).unwrap_or_default();
    let Some(mut bindings) = bindings_of(db, parent).await? else {
        return Ok(Err("The workflow it belongs to is gone.".into()));
    };
    bindings.agents.insert(named("mover").to_owned(), agent);
    bind_now(
        db,
        &bindings,
        named("mover"),
        named("source"),
        named("target"),
    )
    .await
}

/// Put the bound route into `args`: what the mover is handed.
pub fn fill(args: &mut Map<String, Value>, ports: &Ports, bound: &Bound) {
    let thing = args
        .get(&ports.thing)
        .and_then(|v| v.get("object")?.as_str()?.parse().ok())
        .unwrap_or_default();
    let mut trajectory = bound.trajectory(thing);
    trajectory["__identifier"] = json!(TRAJECTORY);
    args.insert(ports.route.clone(), trajectory);
}

/// A carry not handed over yet: its route is still named.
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
    let Ok(Some(ports)) = ports(&action) else {
        return Ok(None);
    };
    Ok(part(&args, &ports.route, "thing")
        .is_none()
        .then_some(Waiting {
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
    let Some(mut w) = waiting(db, task).await? else {
        return Ok(None);
    };
    let bound = match bind(db, &w.ports, w.parent, w.agent, &w.args).await? {
        Ok(bound) => bound,
        Err(unmet) => return Ok(Some(unmet)),
    };
    fill(&mut w.args, &w.ports, &bound);
    // `args_hash` stays the call's: a resend names the same route.
    sqlx::query("UPDATE facade_task SET args = $2 WHERE id = $1 AND is_done = false")
        .bind(task)
        .bind(Value::Object(w.args))
        .execute(db)
        .await?;
    Ok(None)
}

/// `task` became `kind`, in the same transaction: the thing it carries set off, or is where it
/// left it. One a person placed meanwhile stays where they put it.
pub async fn follow(
    conn: &mut PgConnection,
    task: i64,
    kind: &str,
    done: bool,
) -> Result<(), sqlx::Error> {
    if kind == "STARTED" {
        let row: Option<(Value, Value)> = sqlx::query_as(
            "SELECT t.args, ac.args FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id
              WHERE t.id = $1 AND ac.args @> '[{\"identifier\": \"@rekuest/trajectory\"}]'",
        )
        .bind(task)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((Value::Object(args), action)) = row else {
            return Ok(());
        };
        let Ok(Some(ports)) = ports(&action) else {
            return Ok(());
        };
        let id = |key: &str| part(&args, &ports.route, key).and_then(|v| v.parse::<i64>().ok());
        if let (Some(thing), Some(source), Some(target)) = (id("thing"), id("source"), id("target"))
        {
            if let Err(why) = set_off(conn, thing, source, target, Some(task)).await? {
                tracing::warn!(task, thing, "a carried thing could not be followed: {why}");
            }
        }
        return Ok(());
    }
    if !done {
        return Ok(());
    }
    // A `depart` runs on the thing itself, and ends with the thing on the way.
    let carried: Option<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT p.agent_id, p.moving_to_id FROM facade_placement p
           JOIN facade_task t ON t.id = p.state_task_id
          WHERE t.id = $1 AND p.state = 'MOVING' AND t.agent_id <> p.agent_id",
    )
    .bind(task)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((thing, target)) = carried else {
        return Ok(());
    };
    if let (true, Some(target)) = (kind == "COMPLETED", target) {
        match put_in_slot(conn, thing, target, Some(task)).await? {
            Ok(()) => return Ok(()),
            Err(why) => tracing::warn!(task, thing, "a carried thing could not be placed: {why}"),
        }
    }
    sqlx::query(
        "UPDATE facade_placement SET state = 'UNSURE', moving_to_id = NULL, updated_at = now()
          WHERE agent_id = $1",
    )
    .bind(thing)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_thing_and_one_trajectory_make_a_carry() {
        let thing = json!({"key": "plate", "identifier": THING,
            "requires": [{"key": LABEL, "operator": "EQUALS", "value": "plate"}]});
        let route = json!({"key": "route", "identifier": TRAJECTORY});
        let carry = ports(&json!([thing, {"key": "speed"}, route]))
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                carry.thing.as_str(),
                carry.route.as_str(),
                carry.label.as_deref()
            ),
            ("plate", "route", Some("plate"))
        );
        assert_eq!(ports(&json!([thing])), Ok(None));
        assert!(ports(&json!([route])).is_err());
        assert!(ports(&json!([thing, thing, route])).is_err());
    }
}
