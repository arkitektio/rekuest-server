//! Whether a mover could reach a slot at all (RFC-2): what its app declared it reaches, from where
//! it stands. Outside is impossible, inside only maybe, so every doubt counts as within reach:
//! nothing declared, not placed, being moved. Never asked of a freshly taught route. A movable
//! mover reaches from anywhere in its range, whichever way it turns; without one, unchecked.

use rekuest_core::inputs::{AgentRangeInputModel as Range, AgentReachInputModel as Reach};
use serde_json::Value;
use sqlx::PgPool;

use crate::fit::box3;
use crate::place_requires::Found;

/// Frames are placed by hand: a slot this close to the edge (meters) still counts as in reach.
const MARGIN: f64 = 0.05;
/// How many carriers deep a placement may sit.
const MAX_DEPTH: usize = 16;

type Matrix = [[f64; 4]; 4];
type Point = [f64; 3];
/// A placement: its room, pose, carrier, the pose of the slot it is in, its state, and whether
/// that slot is nowhere fixed.
type Placed = (i64, Option<Value>, Option<i64>, Option<Value>, String, bool);

const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// Four rows of four numbers; none is the origin.
fn matrix(value: Option<&Value>) -> Option<Matrix> {
    match value {
        None | Some(Value::Null) => Some(IDENTITY),
        Some(rows) => serde_json::from_value(rows.clone()).ok(),
    }
}

fn compose(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

/// `point`, given in the frame `m` is in, as seen from `m`: poses turn and move, never scale.
fn seen_from(m: &Matrix, point: Point) -> Point {
    let moved: Point = std::array::from_fn(|i| point[i] - m[i][3]);
    std::array::from_fn(|c| (0..3).map(|r| m[r][c] * moved[r]).sum())
}

fn length(p: Point) -> f64 {
    p.iter().map(|v| v * v).sum::<f64>().sqrt()
}

/// The low and high corner of a box centred on its origin and rising from it.
fn bounds([x, y, z]: Point) -> (Point, Point) {
    ([-x / 2.0, 0.0, -z / 2.0], [x / 2.0, y, z / 2.0])
}

/// Why nothing in the slot's box can be reached, or None when some of it might be. Both poses are
/// in the room's frame.
fn outside(reach: &Reach, from: &Matrix, slot: &Matrix, slot_box: Point) -> Option<String> {
    let (low, high) = bounds(slot_box);
    if let Some(outer) = reach.outer {
        let centre = seen_from(slot, std::array::from_fn(|i| from[i][3]));
        let near = length(std::array::from_fn(|i| {
            centre[i] - centre[i].clamp(low[i], high[i])
        }));
        if near > outer + MARGIN {
            return Some(format!("{near:.2} m away, it reaches {outer:.2} m"));
        }
        let far = length(std::array::from_fn(|i| {
            (centre[i] - low[i]).abs().max((centre[i] - high[i]).abs())
        }));
        let inner = reach.inner.unwrap_or(0.0);
        return (far < inner - MARGIN)
            .then(|| format!("{far:.2} m away, too close: it reaches from {inner:.2} m"));
    }
    let (from_low, from_high) = bounds(reach.extent.as_deref()?.try_into().ok()?);
    let corners = (0..8).map(|n| {
        let corner: Point = std::array::from_fn(|i| if n >> i & 1 == 0 { low[i] } else { high[i] });
        let room = std::array::from_fn(|r| {
            (0..3).map(|c| slot[r][c] * corner[c]).sum::<f64>() + slot[r][3]
        });
        seen_from(from, room)
    });
    let (mut least, mut most) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for corner in corners {
        for i in 0..3 {
            least[i] = least[i].min(corner[i]);
            most[i] = most[i].max(corner[i]);
        }
    }
    (0..3)
        .any(|i| least[i] > from_high[i] + MARGIN || most[i] < from_low[i] - MARGIN)
        .then(|| "outside the box it reaches".into())
}

/// As [`outside`], for a mover that goes anywhere in `range` (posed at `from` in the room) and
/// turns any way: measured as balls, so it errs toward reachable.
fn outside_range(
    reach: &Reach,
    at: &Matrix,
    range: &Range,
    from: &Matrix,
    slot: &Matrix,
    slot_box: Point,
) -> Option<String> {
    let shoulder = length(std::array::from_fn(|i| at[i][3]));
    let arm = match (reach.outer, reach.extent.as_deref()) {
        (Some(outer), _) => outer,
        (None, Some([x, y, z])) => length([x / 2.0, *y, z / 2.0]),
        _ => return None,
    };
    let (low, high) = bounds(range.extent.as_slice().try_into().ok()?);
    let half = slot_box.map(|side| side / 2.0);
    let middle = std::array::from_fn(|r| slot[r][1] * half[1] + slot[r][3]);
    let middle = seen_from(from, middle);
    let away = length(std::array::from_fn(|i| {
        middle[i] - middle[i].clamp(low[i], high[i])
    })) - length(half);
    (away > shoulder + arm + MARGIN).then(|| {
        format!(
            "{away:.2} m from where it can go, it reaches {:.2} m",
            shoulder + arm
        )
    })
}

/// The room an agent is in and its pose there, through what carries it. None: nobody knows.
async fn stands(db: &PgPool, agent: i64) -> Result<Option<(i64, Matrix)>, sqlx::Error> {
    let (mut at, mut pose, mut room) = (agent, IDENTITY, None);
    for _ in 0..MAX_DEPTH {
        let row: Option<Placed> = sqlx::query_as(
            "SELECT p.space_id, p.affine_matrix, p.on_id, s.affine_matrix, p.state,
                    s.id IS NOT NULL AND s.affine_matrix IS NULL
               FROM facade_placement p LEFT JOIN facade_slot s ON s.id = p.slot_id
              WHERE p.agent_id = $1",
        )
        .bind(at)
        .fetch_optional(db)
        .await?;
        let Some((space, own, on, slot, state, adrift)) = row else {
            return Ok(None);
        };
        let (Some(own), Some(slot), false) = (
            matrix(own.as_ref()),
            matrix(slot.as_ref()),
            adrift || state == "MOVING",
        ) else {
            return Ok(None);
        };
        pose = compose(&compose(&slot, &own), &pose);
        let room = *room.get_or_insert(space);
        match on {
            Some(carrier) => at = carrier,
            None => return Ok(Some((room, pose))),
        }
    }
    Ok(None)
}

/// Why `mover` could never carry between these slots from where everything stands now, as what a
/// person should do; None when it might.
pub async fn out_of_reach(
    db: &PgPool,
    mover: i64,
    slots: [&Found; 2],
) -> Result<Option<String>, sqlx::Error> {
    let declared: Option<(String, Option<Value>, bool, Option<Value>)> = sqlx::query_as(
        "SELECT a.name, a.reach, a.movable, coalesce(p.range, a.range)
           FROM facade_agent a LEFT JOIN facade_placement p ON p.agent_id = a.id
          WHERE a.id = $1",
    )
    .bind(mover)
    .fetch_optional(db)
    .await?;
    let Some((name, Some(reach), movable, range)) = declared else {
        return Ok(None);
    };
    let Ok(reach) = serde_json::from_value::<Reach>(reach) else {
        return Ok(None);
    };
    let Some(at) = matrix(serde_json::to_value(&reach.affine_matrix).ok().as_ref()) else {
        return Ok(None);
    };
    let Some((room, pose)) = stands(db, mover).await? else {
        return Ok(None);
    };
    // One that moves reaches from its range, posed in its frame as its placement is in the room.
    let range = if movable {
        let Some(range) = range.and_then(|r| serde_json::from_value::<Range>(r).ok()) else {
            return Ok(None);
        };
        let Some(origin) = matrix(serde_json::to_value(&range.affine_matrix).ok().as_ref()) else {
            return Ok(None);
        };
        Some((range, compose(&pose, &origin)))
    } else {
        None
    };
    let from = compose(&pose, &at);
    for slot in slots {
        let Some((slot_room, owner)) = stands(db, slot.owner).await? else {
            continue;
        };
        if slot_room != room {
            return Ok(Some(format!(
                "{name} can't reach {}: it is in another room.",
                slot.name
            )));
        }
        let (slot_pose, extent): (Option<Value>, Option<Value>) =
            sqlx::query_as("SELECT affine_matrix, extent FROM facade_slot WHERE id = $1")
                .bind(slot.id)
                .fetch_one(db)
                .await?;
        let Some(slot_pose) = matrix(slot_pose.as_ref()) else {
            continue;
        };
        let takes = box3(extent.as_ref()).unwrap_or_default();
        let there = compose(&owner, &slot_pose);
        let why = match &range {
            Some((range, origin)) => outside_range(&reach, &at, range, origin, &there, takes),
            None => outside(&reach, &from, &there, takes),
        };
        if let Some(why) = why {
            return Ok(Some(format!(
                "{name} can't reach {} from here ({why}): move one of them.",
                slot.name
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At `x` along the room, turned a quarter about the up axis.
    fn turned(x: f64, y: f64) -> Matrix {
        [
            [0.0, 0.0, 1.0, x],
            [0.0, 1.0, 0.0, y],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    #[test]
    fn a_shell_reaches_the_near_edge_of_a_slot_and_not_its_dead_zone() {
        let arm = Reach {
            outer: Some(0.92),
            inner: Some(0.2),
            ..Reach::default()
        };
        let far = outside(&arm, &IDENTITY, &turned(1.12, 0.0), [0.0; 3]);
        assert_eq!(far.as_deref(), Some("1.12 m away, it reaches 0.92 m"));
        // Turned, the slot's depth of 0.4 m points at the arm: its near edge is within reach.
        let deep = [0.1, 0.1, 0.4];
        assert_eq!(outside(&arm, &IDENTITY, &turned(1.12, 0.0), deep), None);
        assert!(outside(&arm, &IDENTITY, &turned(1.12, 0.0), [0.4, 0.1, 0.1]).is_some());
        let close = outside(&arm, &IDENTITY, &turned(0.1, 0.0), [0.0; 3]);
        assert!(close.unwrap().contains("too close"));
    }

    #[test]
    fn a_box_reaches_what_overlaps_it_in_its_own_frame() {
        let gantry = Reach {
            extent: Some(vec![0.2, 0.3, 1.0]),
            ..Reach::default()
        };
        // Turned, the box's long side runs along the room's x.
        let from = turned(0.0, 0.0);
        assert_eq!(outside(&gantry, &from, &turned(0.45, 0.1), [0.0; 3]), None);
        assert!(outside(&gantry, &from, &turned(0.7, 0.1), [0.0; 3]).is_some());
        assert!(outside(&gantry, &from, &turned(0.0, 0.6), [0.0; 3]).is_some());
    }

    #[test]
    fn a_movable_arm_reaches_from_its_whole_range() {
        let arm = Reach {
            outer: Some(0.9),
            ..Reach::default()
        };
        let rail = Range {
            extent: vec![4.0, 0.0, 0.0],
            affine_matrix: None,
        };
        let away =
            |x: f64| outside_range(&arm, &IDENTITY, &rail, &IDENTITY, &turned(x, 0.0), [0.0; 3]);
        assert_eq!(away(2.8), None);
        assert!(away(3.1).is_some());
    }
}
