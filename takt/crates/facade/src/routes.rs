//! A workflow's routes (RFC-2): `with route.moving(thing)` departs the thing along a route named
//! over the workflow's bindings (`mover`, `opentrons.sample` → `bench.holder`). It is bound here, when it
//! is used: the mover's taught route between the two slots, fresh, its conditions met. Unmet holds
//! that move until a person sees to it.

use serde_json::{json, Map, Value};
use sqlx::PgPool;

use crate::locks::Want;
use crate::place_requires::{bindings_of, resolve, split, Bindings, Found};
use crate::reach::out_of_reach;
use rekuest_core::inputs::RouteStateRequirementInputModel as Requirement;

/// A route bound to agents and slots, and the mover's handle for it.
#[derive(Debug)]
pub struct Bound {
    pub mover: i64,
    pub source: Found,
    pub target: Found,
    pub handle: String,
    /// What the mover's own state must hold to carry along it, as it was taught.
    pub requires: Vec<Value>,
}

impl Bound {
    /// What the mover is handed.
    pub fn trajectory(&self) -> Value {
        json!({
            "handle": self.handle,
            "mover": self.mover.to_string(),
            "source": self.source.id.to_string(),
            "target": self.target.id.to_string(),
        })
    }
}

impl Bound {
    /// The locks a move of `thing` along it takes: it, where it is, and where it goes.
    pub fn wants(&self, thing: i64) -> Vec<Want> {
        vec![
            Want::moving(thing, Some(self.source.id)),
            Want::slot(self.source.owner, &self.source.slot),
            Want::slot(self.target.owner, &self.target.slot),
        ]
    }
}

/// Why a route cannot be used yet, as what a person should do.
pub type Unmet = String;

async fn slot(
    db: &PgPool,
    bindings: &Bindings,
    place: &str,
) -> Result<Result<Found, Unmet>, sqlx::Error> {
    let Some((owner, name)) = split(place) else {
        return Ok(Err(format!("{place:?} names no slot.")));
    };
    Ok(match resolve(db, bindings, owner, name).await? {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(format!("{owner} is not bound in this run.")),
        Err(unmet) => Err(unmet),
    })
}

/// Bind the route `mover`, `source` → `target` of the workflow task `parent`.
pub async fn bind(
    db: &PgPool,
    parent: i64,
    mover: &str,
    source: &str,
    target: &str,
) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    let Some(bindings) = bindings_of(db, parent).await? else {
        return Ok(Err(
            "A route is used from within the workflow that declares it.".into(),
        ));
    };
    bind_now(db, &bindings, mover, source, target).await
}

/// Bind a route under these bindings, to be used right away: its slots are at their pose.
pub async fn bind_now(
    db: &PgPool,
    bindings: &Bindings,
    mover: &str,
    source: &str,
    target: &str,
) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    let bound = match bind_in(db, bindings, mover, source, target).await? {
        Ok(bound) => bound,
        Err(unmet) => return Ok(Err(unmet)),
    };
    Ok(match not_at_its_pose(db, &bound).await? {
        Some(unmet) => Err(unmet),
        None => Ok(bound),
    })
}

/// Why a slot of the route is not at its pose now (its owner's `reachable_when`). Asked when the
/// thing departs, never in a forecast: the workflow may bring the owner there first. Whoever
/// carries it: a person reaches into a device that is not ready no better.
async fn not_at_its_pose(db: &PgPool, bound: &Bound) -> Result<Option<Unmet>, sqlx::Error> {
    let mut unmet = vec![];
    for slot in [&bound.source, &bound.target] {
        let requires: Option<Value> =
            sqlx::query_scalar("SELECT reachable_when FROM facade_slot WHERE id = $1")
                .bind(slot.id)
                .fetch_optional(db)
                .await?
                .flatten();
        let Some(requires) = requires else { continue };
        // What it cannot read it cannot vouch for.
        let Ok(requires) = serde_json::from_value::<Vec<Requirement>>(requires) else {
            unmet.push(format!(
                "{}: when it is reachable is unreadable.",
                slot.name
            ));
            continue;
        };
        let missing = crate::state_now::unmet(db, slot.owner, &requires).await?;
        if !missing.is_empty() {
            unmet.push(format!(
                "{} is out of reach: {}.",
                slot.name,
                missing.join(", ")
            ));
        }
    }
    Ok((!unmet.is_empty()).then(|| unmet.join(" ")))
}

/// Bind a route under these bindings.
pub async fn bind_in(
    db: &PgPool,
    bindings: &Bindings,
    mover: &str,
    source: &str,
    target: &str,
) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    let Some(&mover_id) = bindings.agents.get(mover) else {
        return Ok(Err(format!(
            "The mover {mover:?} is not bound in this run."
        )));
    };
    let source = match slot(db, bindings, source).await? {
        Ok(found) => found,
        Err(unmet) => return Ok(Err(unmet)),
    };
    let target = match slot(db, bindings, target).await? {
        Ok(found) => found,
        Err(unmet) => return Ok(Err(unmet)),
    };
    let mover_row: Option<(String, String)> =
        sqlx::query_as("SELECT name, kind FROM facade_agent WHERE id = $1")
            .bind(mover_id)
            .fetch_optional(db)
            .await?;
    let Some((mover_name, kind)) = mover_row else {
        return Ok(Err(format!("The mover {mover:?} is gone.")));
    };
    let route = format!("{} → {}", source.name, target.name);
    // A person carries along any route, untaught.
    if kind == "HUMAN" {
        return Ok(Ok(Bound {
            mover: mover_id,
            source,
            target,
            handle: route,
            requires: vec![],
        }));
    }
    for slot in [&source, &target] {
        if !fixed(db, slot.id).await? {
            return Ok(Err(format!(
                "{} moves with its owner: no route ends there.",
                slot.name
            )));
        }
    }
    let usable = taught(db, mover_id, &source, &target).await?;
    if !matches!(usable, Some((_, _, false))) {
        if let Some(far) = out_of_reach(db, mover_id, [&source, &target]).await? {
            return Ok(Err(far));
        }
    }
    let (handle, conditions) = match usable {
        None => return Ok(Err(format!("Teach {mover_name} {route}."))),
        Some((_, _, true)) => {
            return Ok(Err(format!(
                "{mover_name}'s route {route} is stale (something was moved since): teach it again."
            )))
        }
        Some((handle, conditions, false)) => (handle, conditions),
    };
    let in_the_way: Vec<i64> = conditions
        .as_ref()
        .and_then(|c| c.get("empty"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            v.as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| v.as_i64())
        })
        .collect();
    if !in_the_way.is_empty() {
        let occupied: Vec<String> = sqlx::query_scalar(
            "SELECT s.name FROM facade_slot s
              WHERE s.id = ANY($1)
                AND (EXISTS (SELECT 1 FROM facade_placement p WHERE p.slot_id = s.id)
                  OR EXISTS (SELECT 1 FROM facade_occupancy o
                              WHERE o.slot_id = s.id AND o.emptied_at IS NULL))",
        )
        .bind(&in_the_way)
        .fetch_all(db)
        .await?;
        if !occupied.is_empty() {
            return Ok(Err(format!(
                "Clear {} (in the way of {mover_name}'s route {route}).",
                occupied.join(", ")
            )));
        }
    }
    let requires = conditions
        .as_ref()
        .and_then(|c| c.get("state"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(Ok(Bound {
        mover: mover_id,
        source,
        target,
        handle,
        requires,
    }))
}

/// Whether a slot has a pose: without one it is only drawn, at an anchor.
async fn fixed(db: &PgPool, slot: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM facade_slot WHERE id = $1 AND affine_matrix IS NOT NULL)",
    )
    .bind(slot)
    .fetch_one(db)
    .await
}

/// The mover's taught route between two slots: its handle, conditions, and whether it is stale
/// (the mover, a slot's owner or what one of them stands on placed anew, or either slot posed
/// anew, since; what carries all of them moved none relative to the others). As Python's
/// `route_is_stale`.
async fn taught(
    db: &PgPool,
    mover: i64,
    source: &Found,
    target: &Found,
) -> Result<Option<(String, Option<Value>, bool)>, sqlx::Error> {
    sqlx::query_as(
        "WITH RECURSIVE under(root, agent, depth) AS (
             SELECT DISTINCT r, r, 0 FROM unnest(ARRAY[$1, $4, $5]::bigint[]) r
             UNION ALL
             SELECT u.root, p.on_id, u.depth + 1
               FROM under u JOIN facade_placement p ON p.agent_id = u.agent
              WHERE p.on_id IS NOT NULL AND u.depth < 16)
         SELECT r.handle, r.conditions,
                EXISTS (SELECT 1 FROM facade_placement p LEFT JOIN facade_slot s ON s.id = p.slot_id
                         WHERE (p.updated_at > r.taught_at OR s.posed_at > r.taught_at)
                           AND p.agent_id IN (SELECT agent FROM under GROUP BY agent
                               HAVING count(DISTINCT root) < (SELECT count(DISTINCT root) FROM under)))
             OR EXISTS (SELECT 1 FROM facade_slot s
                         WHERE s.id IN ($2, $3) AND s.posed_at > r.taught_at)
           FROM facade_taughtroute r
          WHERE r.mover_id = $1 AND r.from_slot_id = $2 AND r.to_slot_id = $3",
    )
    .bind(mover)
    .bind(source.id)
    .bind(target.id)
    .bind(source.owner)
    .bind(target.owner)
    .fetch_optional(db)
    .await
}

/// A pair a person could teach now: the mover is bound and can be taught (it declares a
/// teaching action), both slots resolve, are no dynamic spots and not out of its reach, and no
/// fresh route joins them.
async fn teachable(
    db: &PgPool,
    bindings: &Bindings,
    mover: &str,
    source: &str,
    target: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let Some(&mover_id) = bindings.agents.get(mover) else {
        return Ok(None);
    };
    let (Ok(source), Ok(target)) = (
        slot(db, bindings, source).await?,
        slot(db, bindings, target).await?,
    ) else {
        return Ok(None);
    };
    if let Some((_, _, false)) = taught(db, mover_id, &source, &target).await? {
        return Ok(None);
    }
    if out_of_reach(db, mover_id, [&source, &target])
        .await?
        .is_some()
    {
        return Ok(None);
    }
    let teaching: Option<(i64, String)> = sqlx::query_as(
        "SELECT i.id, i.teaches ->> 'port' FROM facade_implementation i
           JOIN facade_agent a ON a.id = i.agent_id
          WHERE i.agent_id = $1 AND i.teaches IS NOT NULL AND a.kind <> 'HUMAN'
            AND NOT EXISTS (SELECT 1 FROM facade_slot s WHERE s.id IN ($2, $3)
                               AND (s.dynamic OR s.affine_matrix IS NULL))
          ORDER BY i.id LIMIT 1",
    )
    .bind(mover_id)
    .bind(source.id)
    .bind(target.id)
    .fetch_optional(db)
    .await?;
    Ok(teaching.map(|(implementation, port)| {
        json!({
            "mover": mover_id.to_string(),
            "implementation": implementation.to_string(),
            "port": port,
            "fromSlot": source.id.to_string(),
            "toSlot": target.id.to_string(),
            "source": source.name,
            "target": target.name,
        })
    }))
}

fn text<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// The `depart` of a task, if it is one: its thing, the route's three names, its workflow.
pub struct Depart<'a> {
    pub parent: i64,
    pub mover: &'a str,
    pub source: &'a str,
    pub target: &'a str,
}

impl<'a> Depart<'a> {
    pub fn of(parent: Option<i64>, args: &'a Map<String, Value>) -> Option<Self> {
        Some(Self {
            parent: parent?,
            mover: text(args, "mover")?,
            source: text(args, "source")?,
            target: text(args, "target")?,
        })
    }

    /// What keeps `thing` from setting off now: its route, or whoever has it or the place it
    /// goes to.
    pub async fn unmet(&self, db: &PgPool, thing: i64) -> Result<Option<Unmet>, sqlx::Error> {
        Ok(
            match bind(db, self.parent, self.mover, self.source, self.target).await? {
                Ok(bound) => crate::locks::in_the_way(db, self.parent, &bound.wants(thing)).await?,
                Err(unmet) => Some(unmet),
            },
        )
    }
}

/// What keeps a task from running, if it is a thing's `depart` whose route is not usable yet.
pub async fn unmet_for_task(db: &PgPool, task: i64) -> Result<Option<Unmet>, sqlx::Error> {
    let row: Option<(i64, Option<i64>, Value)> = sqlx::query_as(
        "SELECT t.agent_id, t.parent_id, t.args FROM facade_task t
           JOIN facade_implementation i ON i.id = t.implementation_id
           JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.id = $1 AND a.kind = 'THING' AND i.interface = 'depart'",
    )
    .bind(task)
    .fetch_optional(db)
    .await?;
    let Some((thing, parent, Value::Object(args))) = row else {
        return Ok(None);
    };
    let Some(depart) = Depart::of(parent, &args) else {
        return Ok(None);
    };
    depart.unmet(db, thing).await
}

/// The members of a family place (`opentrons.rack[*]`): `opentrons.rack[0]`, … as its owner has them.
async fn members(
    db: &PgPool,
    bindings: &Bindings,
    place: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let Some((owner, family)) =
        split(place).and_then(|(owner, name)| Some((owner, name.strip_suffix("[*]")?)))
    else {
        return Ok(vec![place.to_owned()]);
    };
    let agent = match owner {
        "self" => bindings.own,
        key => bindings.agents.get(key).copied(),
    };
    let Some(agent) = agent else {
        return Ok(vec![]);
    };
    let pattern = format!("{}[%", family.replace('%', "\\%").replace('_', "\\_"));
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM facade_slot WHERE agent_id = $1 AND name LIKE $2 ORDER BY name",
    )
    .bind(agent)
    .bind(&pattern)
    .fetch_all(db)
    .await?;
    Ok(names
        .into_iter()
        .map(|name| format!("{owner}.{name}"))
        .collect())
}

/// What the routes `implementation` declares would do under these bindings (`dependencyTree`):
/// per route, whether it is usable now, or why its move will hold; a multi route per member.
pub async fn forecast(
    db: &PgPool,
    implementation: i64,
    bindings: &Bindings,
) -> Result<Vec<Value>, sqlx::Error> {
    let routes: Option<Value> =
        sqlx::query_scalar("SELECT routes FROM facade_implementation WHERE id = $1")
            .bind(implementation)
            .fetch_optional(db)
            .await?
            .flatten();
    let mut found = vec![];
    for route in routes
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let field = |key: &str| route.get(key).and_then(Value::as_str).unwrap_or_default();
        let (mover, source, target) = (field("mover"), field("source"), field("target"));
        // A family's members, at either end; the other end is one place.
        let sources = members(db, bindings, source).await?;
        let targets = members(db, bindings, target).await?;
        let pairs: Vec<(&String, &String)> = sources
            .iter()
            .flat_map(|s| targets.iter().map(move |t| (s, t)))
            .collect();
        let (mut unmet, mut teach, mut checks) = (vec![], vec![], vec![]);
        for (source, target) in &pairs {
            match bind_in(db, bindings, mover, source, target).await? {
                Err(reason) => {
                    unmet.push(reason);
                    teach.extend(teachable(db, bindings, mover, source, target).await?);
                }
                // The mover's state is the server's to read: the forecast tests it.
                Ok(bound) if !bound.requires.is_empty() => checks.push(json!({
                    "mover": bound.mover.to_string(),
                    "route": format!("{} → {}", bound.source.name, bound.target.name),
                    "requires": bound.requires,
                })),
                Ok(_) => {}
            }
        }
        if pairs.is_empty() {
            unmet.push(format!("No slots match {source} → {target}."));
        }
        found.push(json!({
            "key": field("key"),
            "mover": mover,
            "source": source,
            "target": target,
            "multi": route.get("multi").and_then(Value::as_bool).unwrap_or(false),
            "total": pairs.len(),
            "usable": pairs.len() - unmet.len().min(pairs.len()),
            "unmet": unmet,
            "teach": teach,
            "checks": checks,
        }));
    }
    Ok(found)
}
