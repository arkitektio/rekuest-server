//! Things (kind `THING`, RFC-2): agents that never act. Their builtins (`facade/things.py`) are
//! run here, as soon as a task is delivered, and finish it the way a person's report does
//! ([`message_router::route`]).
//!
//! `place(room?, slot?, on?, pose?)` says where the thing is now: in a slot of a room, in a slot
//! of another agent (`on` and `slot`: a stainer's `in`, a rack's `3`; it moves with it), on an
//! agent without one (a gripper), or at a pose. In a slot, the pose is from the slot's origin.
//! A report, not a command: whoever moved it says so. A thing is in one place: its placements
//! in other rooms are dropped.

use futures::future::BoxFuture;
use serde_json::{json, Map, Value};

use crate::context::Context;
use crate::message_router;
use crate::messages::{AgentFrame, Assign};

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

fn matrix(value: &Value) -> Result<Matrix, String> {
    let rows: Matrix = serde_json::from_value(value.clone())
        .map_err(|_| "A pose is 4 rows of 4 numbers.".to_string())?;
    if rows.len() != 4
        || rows
            .iter()
            .any(|r| r.len() != 4 || r.iter().any(|v| !v.is_finite()))
    {
        return Err("A pose is 4 rows of 4 finite numbers, row-major, in meters with Y up.".into());
    }
    Ok(rows)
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
        PLACE => place(&ctx, agent, &assign.args).await.map(|()| None),
        DEPART => depart(&ctx, agent, parent, task_id, &assign.args)
            .await
            .map(|trajectory| Some(json!({"return0": trajectory}))),
        ARRIVE => arrive(&ctx, agent, task_id).await.map(|()| None),
        UNSURE => unsure(&ctx, agent, task_id).await.map(|()| None),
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

async fn place(ctx: &Context, agent: i64, args: &Map<String, Value>) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("The place could not be kept: {e}");
    let organization: i64 =
        sqlx::query_scalar("SELECT organization_id FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_one(&ctx.db)
            .await
            .map_err(db)?;
    let on: Option<i64> = match args.get("on") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| value.as_i64())
                .ok_or("`on` is an agent id.")?,
        ),
    };
    let room = text(args, "room");
    let slot = text(args, "slot");
    let pose = match args.get("pose") {
        None | Some(Value::Null) => None,
        Some(value) => Some(matrix(value)?),
    };

    // The room: the carrier's, when it sits on one; else the one named.
    let space: i64 = match on {
        Some(carrier) => {
            if carrier == agent {
                return Err("A thing cannot sit on itself.".into());
            }
            let mut at = carrier;
            for _ in 0..MAX_DEPTH {
                let next: Option<Option<i64>> = sqlx::query_scalar(
                    "SELECT on_id FROM facade_placement WHERE agent_id = $1 LIMIT 1",
                )
                .bind(at)
                .fetch_optional(&ctx.db)
                .await
                .map_err(db)?;
                match next.flatten() {
                    Some(n) if n == agent => {
                        return Err(
                            "That would put the thing on itself, through what it carries.".into(),
                        )
                    }
                    Some(n) => at = n,
                    None => break,
                }
            }
            let carried_in: Option<i64> = sqlx::query_scalar(
                "SELECT p.space_id FROM facade_placement p JOIN facade_agent a ON a.id = p.agent_id
                  WHERE p.agent_id = $1 AND a.organization_id = $2
                  ORDER BY p.updated_at DESC LIMIT 1",
            )
            .bind(carrier)
            .bind(organization)
            .fetch_optional(&ctx.db)
            .await
            .map_err(db)?;
            carried_in.ok_or(format!(
                "Agent {carrier} is in no room yet: place it first."
            ))?
        }
        None => {
            let room = room.as_deref().ok_or("Say the room, or what it sits on.")?;
            sqlx::query_scalar(
                "SELECT id FROM facade_space WHERE organization_id = $1 AND reference = $2",
            )
            .bind(organization)
            .bind(room)
            .fetch_optional(&ctx.db)
            .await
            .map_err(db)?
            .ok_or(format!("No room {room:?}: keep a pose there first."))?
        }
    };

    // A slot of what it sits on, else of the room; the pose is from its origin.
    let slot_id: Option<i64> = match slot.as_deref() {
        Some(name) => {
            let found: Option<i64> = match on {
                Some(carrier) => sqlx::query_scalar(
                    "SELECT id FROM facade_slot WHERE agent_id = $1 AND name = $2",
                )
                .bind(carrier)
                .bind(name)
                .fetch_optional(&ctx.db)
                .await
                .map_err(db)?,
                None => sqlx::query_scalar(
                    "SELECT id FROM facade_slot WHERE space_id = $1 AND name = $2",
                )
                .bind(space)
                .bind(name)
                .fetch_optional(&ctx.db)
                .await
                .map_err(db)?,
            };
            Some(found.ok_or(match on {
                Some(carrier) => format!("Agent {carrier} has no slot {name:?}."),
                None => format!("No slot {name:?} in that room."),
            })?)
        }
        None => None,
    };
    let pose = pose.unwrap_or_else(identity);

    let mut tx = ctx.db.begin().await.map_err(db)?;
    sqlx::query("DELETE FROM facade_placement WHERE agent_id = $1 AND space_id <> $2")
        .bind(agent)
        .bind(space)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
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
    .bind(slot_id)
    .bind(on)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    sqlx::query("UPDATE facade_space SET updated_at = now() WHERE id = $1")
        .bind(space)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(())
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
    // Where it is now: in the source slot, unless it was placed elsewhere since.
    let placed = sqlx::query(
        "UPDATE facade_placement SET state = 'MOVING', moving_to_id = $2, state_task_id = $3,
                updated_at = now()
          WHERE agent_id = $1",
    )
    .bind(agent)
    .bind(bound.target.id)
    .bind(task)
    .execute(&ctx.db)
    .await
    .map_err(db)?;
    if placed.rows_affected() == 0 {
        // Never placed: it starts in the source slot.
        let mut start = Map::new();
        put_slot(&mut start, bound.source.id, ctx).await?;
        place(ctx, agent, &start).await?;
        sqlx::query(
            "UPDATE facade_placement SET state = 'MOVING', moving_to_id = $2, state_task_id = $3
              WHERE agent_id = $1",
        )
        .bind(agent)
        .bind(bound.target.id)
        .bind(task)
        .execute(&ctx.db)
        .await
        .map_err(db)?;
    }
    Ok(bound.trajectory(agent))
}

/// `place` arguments for slot `slot`: on its owner, or in its room.
async fn put_slot(args: &mut Map<String, Value>, slot: i64, ctx: &Context) -> Result<(), String> {
    let (name, owner, room): (String, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT s.name, s.agent_id, r.reference FROM facade_slot s
           LEFT JOIN facade_space r ON r.id = s.space_id WHERE s.id = $1",
    )
    .bind(slot)
    .fetch_one(&ctx.db)
    .await
    .map_err(|e| format!("The move could not be kept: {e}"))?;
    args.insert("slot".into(), json!(name));
    match (owner, room) {
        (Some(owner), _) => args.insert("on".into(), json!(owner.to_string())),
        (None, room) => args.insert("room".into(), json!(room)),
    };
    Ok(())
}

/// The move ended well: it is in the slot it was carried to.
async fn arrive(ctx: &Context, agent: i64, task: Option<i64>) -> Result<(), String> {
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
    let mut args = Map::new();
    put_slot(&mut args, target, ctx).await?;
    place(ctx, agent, &args).await?;
    sqlx::query("UPDATE facade_placement SET state_task_id = $2 WHERE agent_id = $1")
        .bind(agent)
        .bind(task)
        .execute(&ctx.db)
        .await
        .map_err(db)?;
    Ok(())
}

/// The move failed: it is last known where it was, unsure.
async fn unsure(ctx: &Context, agent: i64, task: Option<i64>) -> Result<(), String> {
    sqlx::query(
        "UPDATE facade_placement SET state = 'UNSURE', moving_to_id = NULL, state_task_id = $2,
                updated_at = now()
          WHERE agent_id = $1",
    )
    .bind(agent)
    .bind(task)
    .execute(&ctx.db)
    .await
    .map_err(|e| format!("The move could not be kept: {e}"))?;
    Ok(())
}
