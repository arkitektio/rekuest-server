//! Things (kind `THING`, RFC-2): agents that never act. Their builtins (`facade/things.py`) are
//! run here, as soon as a task is delivered, and finish it the way a person's report does
//! ([`message_router::route`]).
//!
//! `place(on?, slot?, room?, pose?)` says where the thing is now: in a slot of another agent
//! (`on` and `slot`: a stainer's `in`, a rack's `3`; it moves with it), its pose from the slot's
//! origin; or standing in a room itself (`room` and `pose`: a bench, or what a person put down
//! there; the room's stage records each hand move so, with the pose it was left at).
//! A report, not a command: whoever moved it says so. A thing is in one place: its placements
//! in other rooms are dropped.

use futures::future::BoxFuture;
use serde_json::{json, Map, Value};
use sqlx::PgConnection;

use crate::context::Context;
use crate::locks::{self, Want};
use crate::message_router;
use crate::messages::{AgentFrame, Assign};
use crate::persist::{run_after, After};

/// The interface of the `place` builtin.
pub const PLACE: &str = "place";
/// A workflow's move begins (`route.moving(thing)`), ends well, or fails ([`crate::routes`]).
pub const DEPART: &str = "depart";
pub const ARRIVE: &str = "arrive";
pub const UNSURE: &str = "unsure";
/// How many carriers deep a placement may sit (a plate on a holder on a rack on a robot).
const MAX_DEPTH: usize = 16;

type Matrix = Vec<Vec<f64>>;

fn identity() -> Matrix {
    (0..4)
        .map(|r| (0..4).map(|c| if r == c { 1.0 } else { 0.0 }).collect())
        .collect()
}

fn text(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Run `assign` on the thing `agent` and report its end. Never fails: a refusal fails the task.
/// Boxed, as reporting routes back through delivery, which spawns this.
pub fn run(ctx: Context, agent: i64, assign: Assign) -> BoxFuture<'static, ()> {
    Box::pin(run_inner(ctx, agent, assign))
}

async fn run_inner(ctx: Context, agent: i64, assign: Assign) {
    let task = assign.task.clone();
    let task_id: Option<i64> = task.parse().ok();
    let parent: Option<i64> = assign.parent.as_deref().and_then(|p| p.parse().ok());
    let outcome = match assign.interface.as_str() {
        PLACE => place(&ctx, agent, task_id, &assign.args)
            .await
            .map(|()| None),
        DEPART => depart(&ctx, agent, parent, task_id, &assign.args)
            .await
            .map(|trajectory| Some(json!({"return0": trajectory}))),
        ARRIVE => arrive(&ctx, agent, parent, task_id).await.map(|()| None),
        UNSURE => unsure(&ctx, agent, parent, task_id).await.map(|()| None),
        other => Err(format!(
            "A thing does nothing but place and move, not {other:?}."
        )),
    };
    let mut frames = vec![json!({"type": "STARTED", "task": task})];
    match outcome {
        Ok(returns) => {
            if let Some(returns) = returns {
                frames.push(json!({"type": "YIELD", "task": task, "returns": returns}));
            }
            frames.push(json!({"type": "COMPLETED", "task": task}));
        }
        Err(error) => frames.push(json!({"type": "FAILED", "task": task, "error": error})),
    }
    for mut frame in frames {
        frame["id"] = json!(uuid::Uuid::new_v4().to_string());
        let parsed: AgentFrame = match serde_json::from_value(frame) {
            Ok(parsed) => parsed,
            Err(e) => {
                tracing::error!(agent, "a thing's report did not parse: {e}");
                return;
            }
        };
        if let Err(e) = message_router::route(&ctx, agent, &parsed, None).await {
            tracing::error!(agent, task, "a thing's report was refused: {e}");
            return;
        }
    }
}

/// `pose` when it is one: four rows of four finite numbers.
fn pose_of(args: &Map<String, Value>) -> Result<Option<Matrix>, String> {
    match args.get("pose") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => serde_json::from_value::<Matrix>(value.clone())
            .ok()
            .filter(|rows| {
                rows.len() == 4
                    && rows
                        .iter()
                        .all(|row| row.len() == 4 && row.iter().all(|v| v.is_finite()))
            })
            .map(Some)
            .ok_or_else(|| {
                "A pose is 4 rows of 4 finite numbers, row-major, in meters with Y up.".into()
            }),
    }
}

async fn place(
    ctx: &Context,
    agent: i64,
    task: Option<i64>,
    args: &Map<String, Value>,
) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("The place could not be kept: {e}");
    let organization: i64 =
        sqlx::query_scalar("SELECT organization_id FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_one(&ctx.db)
            .await
            .map_err(db)?;
    let pose = pose_of(args)?;
    let carrier: Option<i64> = args.get("on").and_then(|value| {
        value
            .as_str()
            .and_then(|s| s.parse().ok())
            .or_else(|| value.as_i64())
    });
    // In a slot of an agent or of another thing (its pose from the slot's origin, the origin
    // itself when none is given); or standing in a room itself, at a pose: a bench, a frame,
    // what a person put down there (the room's stage records it so).
    let mut wants = vec![Want::moving(agent, None)];
    let (space, slot_id, on, pose): (i64, Option<i64>, Option<i64>, Matrix) = match carrier {
        Some(carrier) => {
            let name = text(args, "slot").ok_or("`slot` is the slot of `on` it is in.")?;
            let mut conn = ctx.db.acquire().await.map_err(db)?;
            let space = room_on(&mut conn, agent, carrier).await.map_err(db)??;
            let slot_id: i64 =
                sqlx::query_scalar("SELECT id FROM facade_slot WHERE agent_id = $1 AND name = $2")
                    .bind(carrier)
                    .bind(&name)
                    .fetch_optional(&ctx.db)
                    .await
                    .map_err(db)?
                    .ok_or(format!("Agent {carrier} has no slot {name:?}."))?;
            wants.push(Want::slot(carrier, &name));
            (
                space,
                Some(slot_id),
                Some(carrier),
                pose.unwrap_or_else(identity),
            )
        }
        None => {
            let room = text(args, "room")
                .ok_or("Say where it is: `on` and `slot`, or a `room` and a `pose`.")?;
            let pose = pose.ok_or("Standing in a room itself, it needs a `pose` there.")?;
            let space: i64 = sqlx::query_scalar(
                "SELECT id FROM facade_space WHERE organization_id = $1 AND reference = $2",
            )
            .bind(organization)
            .bind(&room)
            .fetch_optional(&ctx.db)
            .await
            .map_err(db)?
            .ok_or(format!("There is no room {room:?}."))?;
            (space, None, None, pose)
        }
    };

    // Whoever is moving it says where it is, nobody else.
    if let Some(task) = task {
        if let Some(why) = locks::held_by_others(&ctx.db, task, &wants)
            .await
            .map_err(db)?
        {
            return Err(why);
        }
    }
    let mut tx = ctx.db.begin().await.map_err(db)?;
    put(&mut tx, agent, space, slot_id, on, pose)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(())
}

/// The room `agent` is in once it sits on `carrier`: the carrier's. Never on itself.
async fn room_on(
    conn: &mut PgConnection,
    agent: i64,
    carrier: i64,
) -> Result<Result<i64, String>, sqlx::Error> {
    if carrier == agent {
        return Ok(Err("A thing cannot sit on itself.".into()));
    }
    let mut at = carrier;
    for _ in 0..MAX_DEPTH {
        let next: Option<Option<i64>> =
            sqlx::query_scalar("SELECT on_id FROM facade_placement WHERE agent_id = $1 LIMIT 1")
                .bind(at)
                .fetch_optional(&mut *conn)
                .await?;
        match next.flatten() {
            Some(n) if n == agent => {
                return Ok(Err(
                    "That would put the thing on itself, through what it carries.".into(),
                ))
            }
            Some(n) => at = n,
            None => break,
        }
    }
    let space: Option<i64> = sqlx::query_scalar(
        "SELECT p.space_id FROM facade_placement p
           JOIN facade_agent a ON a.id = p.agent_id JOIN facade_agent t ON t.id = $2
          WHERE p.agent_id = $1 AND a.organization_id = t.organization_id
          ORDER BY p.updated_at DESC LIMIT 1",
    )
    .bind(carrier)
    .bind(agent)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(space.ok_or(format!(
        "Agent {carrier} is in no room yet: place it first."
    )))
}

/// `agent` is placed: there, and nowhere else.
async fn put(
    conn: &mut PgConnection,
    agent: i64,
    space: i64,
    slot: Option<i64>,
    on: Option<i64>,
    pose: Matrix,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM facade_placement WHERE agent_id = $1 AND space_id <> $2")
        .bind(agent)
        .bind(space)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO facade_placement (space_id, agent_id, role, affine_matrix, slot_id, on_id, created_at, updated_at)
         VALUES ($1, $2, 'place', $3, $4, $5, now(), now())
         ON CONFLICT (space_id, agent_id) DO UPDATE
           SET affine_matrix = $3, slot_id = $4, on_id = $5, state = 'PLACED',
               moving_to_id = NULL, updated_at = now()",
    )
    .bind(space)
    .bind(agent)
    .bind(json!(pose))
    .bind(slot)
    .bind(on)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE facade_space SET updated_at = now() WHERE id = $1")
        .bind(space)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// `agent` sits in `slot`, at its origin, as `task` says.
pub async fn put_in_slot(
    conn: &mut PgConnection,
    agent: i64,
    slot: i64,
    task: Option<i64>,
) -> Result<Result<(), String>, sqlx::Error> {
    let owner: Option<i64> = sqlx::query_scalar("SELECT agent_id FROM facade_slot WHERE id = $1")
        .bind(slot)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(owner) = owner else {
        return Ok(Err("The slot is gone.".into()));
    };
    let space = match room_on(conn, agent, owner).await? {
        Ok(space) => space,
        Err(why) => return Ok(Err(why)),
    };
    put(conn, agent, space, Some(slot), Some(owner), identity()).await?;
    sqlx::query("UPDATE facade_placement SET state_task_id = $2 WHERE agent_id = $1")
        .bind(agent)
        .bind(task)
        .execute(&mut *conn)
        .await?;
    Ok(Ok(()))
}

/// `agent` is on its way to `target`, carried by `task`: from where it is now, or from the
/// `source` slot when it was never placed.
pub async fn set_off(
    conn: &mut PgConnection,
    agent: i64,
    source: Option<i64>,
    target: i64,
    task: Option<i64>,
) -> Result<Result<(), String>, sqlx::Error> {
    let placed: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM facade_placement WHERE agent_id = $1)")
            .bind(agent)
            .fetch_one(&mut *conn)
            .await?;
    if !placed {
        let Some(source) = source else {
            return Ok(Err(
                "It was never placed: nobody knows where it sets off from.".into(),
            ));
        };
        if let Err(why) = put_in_slot(conn, agent, source, task).await? {
            return Ok(Err(why));
        }
    }
    sqlx::query(
        "UPDATE facade_placement SET state = 'MOVING', moving_to_id = $2, state_task_id = $3,
                updated_at = now()
          WHERE agent_id = $1",
    )
    .bind(agent)
    .bind(target)
    .bind(task)
    .execute(&mut *conn)
    .await?;
    Ok(Ok(()))
}

/// Bind the route the thing departs on and mark it moving; the mover's trajectory is returned.
async fn depart(
    ctx: &Context,
    agent: i64,
    parent: Option<i64>,
    task: Option<i64>,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    let db = |e: sqlx::Error| format!("The move could not be kept: {e}");
    let route = crate::routes::Depart::of(parent, args)
        .ok_or("A move is made from a workflow, along one of its routes.")?;
    let bound = crate::routes::bind(
        &ctx.db,
        route.parent,
        route.mover,
        route.source,
        route.target,
    )
    .await
    .map_err(db)?
    .map_err(|unmet| format!("The route cannot be used: {unmet}"))?;
    let mut tx = ctx.db.begin().await.map_err(db)?;
    let mut after = vec![];
    // The run has the thing until it arrives: what it calls meanwhile runs under that.
    locks::take_now(
        &mut tx,
        route.parent,
        &departed(agent),
        bound.wants(agent),
        &mut after,
    )
    .await
    .map_err(db)??;
    set_off(&mut tx, agent, Some(bound.source.id), bound.target.id, task)
        .await
        .map_err(db)??;
    tx.commit().await.map_err(db)?;
    run_after(ctx, after).await;
    let mut trajectory = bound.trajectory();
    trajectory["thing"] = json!(agent.to_string());
    Ok(trajectory)
}

/// What a run takes a thing's locks for while it moves it (`route.moving(thing)`).
fn departed(thing: i64) -> String {
    format!("depart:{thing}")
}

/// The run's move of `agent` is over: its locks are free.
async fn landed(
    conn: &mut PgConnection,
    agent: i64,
    parent: Option<i64>,
) -> Result<Vec<After>, sqlx::Error> {
    let mut after = vec![];
    if let Some(parent) = parent {
        locks::release_in(conn, parent, &departed(agent), &mut after).await?;
    }
    Ok(after)
}

/// The move ended well: it is in the slot it was carried to.
async fn arrive(
    ctx: &Context,
    agent: i64,
    parent: Option<i64>,
    task: Option<i64>,
) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("The move could not be kept: {e}");
    let target: Option<i64> = sqlx::query_scalar(
        "SELECT moving_to_id FROM facade_placement
          WHERE agent_id = $1 AND state = 'MOVING' AND moving_to_id IS NOT NULL LIMIT 1",
    )
    .bind(agent)
    .fetch_optional(&ctx.db)
    .await
    .map_err(db)?;
    let target = target.ok_or("It is not being moved: depart first.")?;
    let mut tx = ctx.db.begin().await.map_err(db)?;
    put_in_slot(&mut tx, agent, target, task)
        .await
        .map_err(db)??;
    let after = landed(&mut tx, agent, parent).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    run_after(ctx, after).await;
    Ok(())
}

/// A run ended with its thing on the way (cancelled, crashed, or it never said): it is unsure
/// where that is. What it finished says so itself ([`arrive`], [`unsure`]), as a carry's own end
/// does ([`crate::carry::follow`]).
pub async fn left_moving(ctx: &Context, run: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE facade_placement p
            SET state = 'UNSURE', moving_to_id = NULL, updated_at = now()
           FROM facade_task t
          WHERE p.state = 'MOVING' AND t.id = p.state_task_id AND t.parent_id = $1
            AND t.agent_id = p.agent_id",
    )
    .bind(run)
    .execute(&ctx.db)
    .await?;
    Ok(())
}

/// The move failed: it is last known where it was, unsure.
async fn unsure(
    ctx: &Context,
    agent: i64,
    parent: Option<i64>,
    task: Option<i64>,
) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("The move could not be kept: {e}");
    let mut tx = ctx.db.begin().await.map_err(db)?;
    if let Some(task) = task {
        unsure_in(&mut tx, agent, task).await.map_err(db)?;
    }
    let after = landed(&mut tx, agent, parent).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    run_after(ctx, after).await;
    Ok(())
}

/// [`unsure`] inside a transaction of the caller's, as `task` says.
pub async fn unsure_in(conn: &mut PgConnection, agent: i64, task: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE facade_placement SET state = 'UNSURE', moving_to_id = NULL, state_task_id = $2,
                updated_at = now()
          WHERE agent_id = $1",
    )
    .bind(agent)
    .bind(task)
    .execute(conn)
    .await?;
    Ok(())
}
