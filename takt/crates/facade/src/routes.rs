//! A workflow's routes (RFC-2), named over its bindings (`mover`, `opentrons.sample` →
//! `bench.holder`) and handed to the robot that moves something along one ([`crate::carry`]). One
//! is bound here, when it is used: the mover's taught route between the two slots, fresh, its
//! conditions met. Teaching is setup: a run whose routes no mover was taught does not start
//! ([`missing`]). What passes by itself (something in the way) holds the move.

use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};

use crate::locks::Want;
use crate::place_requires::{name_of, resolve, split, Bindings, Found};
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
    if let Some(unmet) = not_at_its_pose(db, &bound).await? {
        return Ok(Err(unmet));
    }
    Ok(match mover_not_ready(db, &bound).await? {
        Some(unmet) => Err(unmet),
        None => Ok(bound),
    })
}

/// What the mover's own state does not hold of what the route was taught with. Asked when it
/// sets off, like the slots' poses: the workflow may mount the gripper first.
pub async fn mover_not_ready(db: &PgPool, bound: &Bound) -> Result<Option<Unmet>, sqlx::Error> {
    if bound.requires.is_empty() {
        return Ok(None);
    }
    let mover = name_of(db, bound.mover).await?;
    let requires = Value::Array(bound.requires.clone());
    // What it cannot read it cannot vouch for.
    let Ok(requires) = serde_json::from_value::<Vec<Requirement>>(requires) else {
        return Ok(Some(format!(
            "What {mover} must hold to go along {} is unreadable: teach it again.",
            bound.handle
        )));
    };
    let mut conn = db.acquire().await?;
    let missing = crate::state_now::unmet(&mut conn, bound.mover, &requires).await?;
    Ok((!missing.is_empty()).then(|| format!("{mover} is not ready: {}.", missing.join(", "))))
}

/// Why a slot of the route is not at its pose now. Asked when the thing sets off, never in a
/// forecast: the workflow may bring the owner there first. Whoever carries it: a person reaches
/// into a device that is not ready no better.
async fn not_at_its_pose(db: &PgPool, bound: &Bound) -> Result<Option<Unmet>, sqlx::Error> {
    let mut conn = db.acquire().await?;
    let mut unmet = vec![];
    for slot in [&bound.source, &bound.target] {
        unmet.extend(away(&mut conn, slot.owner, &slot.slot, &slot.name).await?);
    }
    Ok((!unmet.is_empty()).then(|| unmet.join(" ")))
}

/// Why the slot `slot` of `owner`, which a person knows as `name`, is not at its pose now (its
/// `reachable_when`, on its owner's state).
pub async fn away(
    conn: &mut PgConnection,
    owner: i64,
    slot: &str,
    name: &str,
) -> Result<Option<Unmet>, sqlx::Error> {
    let requires: Option<Value> = sqlx::query_scalar(
        "SELECT reachable_when FROM facade_slot WHERE agent_id = $1 AND name = $2",
    )
    .bind(owner)
    .bind(slot)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let Some(requires) = requires else {
        return Ok(None);
    };
    // What it cannot read it cannot vouch for.
    let Ok(requires) = serde_json::from_value::<Vec<Requirement>>(requires) else {
        return Ok(Some(format!("{name}: when it is reachable is unreadable.")));
    };
    let missing = crate::state_now::unmet(conn, owner, &requires).await?;
    Ok((!missing.is_empty()).then(|| format!("{name} is out of reach: {}.", missing.join(", "))))
}

/// A route as it was set up, and the slots that must be empty to carry along it.
type SetUp = (Bound, Vec<i64>);

/// The route of `mover` between two slots under these bindings, as it was set up. `Err`: what a
/// person must do once before anything goes along it.
async fn set_up_in(
    db: &PgPool,
    bindings: &Bindings,
    mover: &str,
    source: &str,
    target: &str,
) -> Result<Result<SetUp, Unmet>, sqlx::Error> {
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
    set_up(db, mover_id, source, target).await
}

/// Bind a route under these bindings.
async fn bind_in(
    db: &PgPool,
    bindings: &Bindings,
    mover: &str,
    source: &str,
    target: &str,
) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    match set_up_in(db, bindings, mover, source, target).await? {
        Ok(route) => clear(db, route).await,
        Err(unmet) => Ok(Err(unmet)),
    }
}

/// The route of `mover_id` between two slots, to be used now.
pub async fn bind_between(
    db: &PgPool,
    mover_id: i64,
    source: Found,
    target: Found,
) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    match set_up(db, mover_id, source, target).await? {
        Ok(route) => clear(db, route).await,
        Err(unmet) => Ok(Err(unmet)),
    }
}

/// The route, if nothing is in its way.
async fn clear(db: &PgPool, (bound, empty): SetUp) -> Result<Result<Bound, Unmet>, sqlx::Error> {
    if empty.is_empty() {
        return Ok(Ok(bound));
    }
    let occupied: Vec<String> = sqlx::query_scalar(
        "SELECT s.name FROM facade_slot s
          WHERE s.id = ANY($1)
            AND EXISTS (SELECT 1 FROM facade_placement p WHERE p.slot_id = s.id)",
    )
    .bind(&empty)
    .fetch_all(db)
    .await?;
    if occupied.is_empty() {
        return Ok(Ok(bound));
    }
    Ok(Err(format!(
        "Clear {} (in the way of {}'s route {} → {}).",
        occupied.join(", "),
        name_of(db, bound.mover).await?,
        bound.source.name,
        bound.target.name
    )))
}

/// The mover's route between two slots as it was taught, fresh. Nobody teaches a person.
async fn set_up(
    db: &PgPool,
    mover_id: i64,
    source: Found,
    target: Found,
) -> Result<Result<SetUp, Unmet>, sqlx::Error> {
    let mover_row: Option<(String, String)> =
        sqlx::query_as("SELECT name, kind FROM facade_agent WHERE id = $1")
            .bind(mover_id)
            .fetch_optional(db)
            .await?;
    let Some((mover_name, kind)) = mover_row else {
        return Ok(Err("The mover is gone.".into()));
    };
    let route = format!("{} → {}", source.name, target.name);
    // A person carries along any route, untaught.
    if kind == "HUMAN" {
        let bound = Bound {
            mover: mover_id,
            source,
            target,
            handle: route,
            requires: vec![],
        };
        return Ok(Ok((bound, vec![])));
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
    let empty: Vec<i64> = conditions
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
    let requires = conditions
        .as_ref()
        .and_then(|c| c.get("state"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let bound = Bound {
        mover: mover_id,
        source,
        target,
        handle,
        requires,
    };
    Ok(Ok((bound, empty)))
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

/// A family place (`opentrons.rack[*]`).
struct Family<'a> {
    /// As the workflow names it: `opentrons`, `rack`.
    owner: &'a str,
    name: &'a str,
    agent: i64,
    /// Its agent's own name for it.
    own: String,
}

impl Family<'_> {
    /// Its agent's slot `slot`, if it is a member, as the workflow names it.
    fn place(&self, slot: &str) -> Option<String> {
        let member = slot
            .strip_prefix(&self.own)
            .filter(|m| m.starts_with('['))?;
        Some(format!("{}.{}{member}", self.owner, self.name))
    }

    fn pattern(&self) -> String {
        format!("{}[%", self.own.replace('%', "\\%").replace('_', "\\_"))
    }
}

/// `place` when it names a whole family: `Err`, its owner is not bound.
fn family<'a>(bindings: &Bindings, place: &'a str) -> Option<Result<Family<'a>, Unmet>> {
    let (owner, name) = split(place)?;
    let name = name.strip_suffix("[*]")?;
    let agent = match owner {
        "self" => bindings.own,
        key => bindings.agents.get(key).copied(),
    };
    Some(match agent {
        Some(agent) => Ok(Family {
            owner,
            name,
            agent,
            own: bindings.slot_of(owner, agent, name),
        }),
        None => Err(format!("{owner} is not bound in this run.")),
    })
}

/// The members of a family place: `opentrons.rack[0]`, … as its owner has them.
async fn members(
    db: &PgPool,
    bindings: &Bindings,
    place: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let family = match family(bindings, place) {
        None => return Ok(vec![place.to_owned()]),
        Some(Err(_)) => return Ok(vec![]),
        Some(Ok(family)) => family,
    };
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM facade_slot WHERE agent_id = $1 AND name LIKE $2
          ORDER BY length(name), name",
    )
    .bind(family.agent)
    .bind(family.pattern())
    .fetch_all(db)
    .await?;
    Ok(names.iter().filter_map(|slot| family.place(slot)).collect())
}

/// Where a move starts: `source`, or for a whole family (`from_rack.of(holder)`) the member
/// `thing` is in.
pub async fn start(
    db: &PgPool,
    bindings: &Bindings,
    source: &str,
    thing: Option<i64>,
) -> Result<Result<String, Unmet>, sqlx::Error> {
    let family = match family(bindings, source) {
        None => return Ok(Ok(source.to_owned())),
        Some(Err(unmet)) => return Ok(Err(unmet)),
        Some(Ok(family)) => family,
    };
    let Some(thing) = thing else {
        return Ok(Err(format!(
            "A route from anywhere in {source} is for one thing."
        )));
    };
    let slot: Option<String> = sqlx::query_scalar(
        "SELECT s.name FROM facade_placement p JOIN facade_slot s ON s.id = p.slot_id
          WHERE p.agent_id = $1 AND s.agent_id = $2",
    )
    .bind(thing)
    .bind(family.agent)
    .fetch_optional(db)
    .await?;
    Ok(match slot.and_then(|slot| family.place(&slot)) {
        Some(place) => Ok(place),
        None => Err(format!(
            "{} is not in {}.{}: put it there.",
            name_of(db, thing).await?,
            family.owner,
            family.name
        )),
    })
}

/// Where a move may end: `target`, or of a whole family (`to_rack.free()`) the members nothing is
/// in, on its way to, or locked for. `Err`: there is none.
pub async fn ends(
    db: &PgPool,
    bindings: &Bindings,
    target: &str,
) -> Result<Result<Vec<String>, Unmet>, sqlx::Error> {
    let family = match family(bindings, target) {
        None => return Ok(Ok(vec![target.to_owned()])),
        Some(Err(unmet)) => return Ok(Err(unmet)),
        Some(Ok(family)) => family,
    };
    let free: Vec<String> = sqlx::query_scalar(
        "WITH heading AS MATERIALIZED (
             SELECT route.value ->> 'target' AS slot
               FROM facade_task t JOIN facade_action ac ON ac.id = t.action_id,
                    jsonb_each(CASE jsonb_typeof(t.args) WHEN 'object' THEN t.args ELSE '{}' END) route
              WHERE t.is_done = false AND ac.args @> '[{\"identifier\": \"@rekuest/trajectory\"}]'
                AND route.value ->> '__identifier' = '@rekuest/trajectory'
                AND route.value ->> 'handle' IS NOT NULL)
         SELECT s.name FROM facade_slot s
          WHERE s.agent_id = $1 AND s.name LIKE $2
            AND NOT EXISTS (SELECT 1 FROM facade_placement p
                             WHERE p.slot_id = s.id OR p.moving_to_id = s.id)
            AND NOT EXISTS (SELECT 1 FROM facade_lock l
                             WHERE l.agent_id = s.agent_id AND l.key = 'slot:' || s.name
                               AND l.hold_by_id IS NOT NULL)
            AND NOT EXISTS (SELECT 1 FROM heading h WHERE h.slot = s.id::text)
          ORDER BY length(s.name), s.name",
    )
    .bind(family.agent)
    .bind(family.pattern())
    .fetch_all(db)
    .await?;
    if free.is_empty() {
        return Ok(Err(format!(
            "Clear a place in {}.{}.",
            family.owner, family.name
        )));
    }
    Ok(Ok(free
        .iter()
        .filter_map(|slot| family.place(slot))
        .collect()))
}

/// A declared route, over the bindings of the workflow in a run's tree that declares it.
struct Declared {
    bindings: Bindings,
    route: Value,
}

impl Declared {
    fn field(&self, key: &str) -> &str {
        self.route
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn flag(&self, key: &str) -> bool {
        self.route.get(key).and_then(Value::as_bool) == Some(true)
    }

    /// Whether the run may start before it is taught: it says so, or it is between or by agents
    /// the run goes without (an optional dependency).
    fn dispensable(&self) -> bool {
        let bound = |owner: &str| owner == "self" || self.bindings.agents.contains_key(owner);
        self.flag("optional")
            || !bound(self.field("mover"))
            || ["source", "target"]
                .into_iter()
                .filter_map(|end| split(self.field(end)))
                .any(|(owner, _)| !bound(owner))
    }

    /// Its slots, two by two: a family's members, at either end; the other end is one place.
    async fn pairs(&self, db: &PgPool) -> Result<Vec<(String, String)>, sqlx::Error> {
        let sources = members(db, &self.bindings, self.field("source")).await?;
        let targets = members(db, &self.bindings, self.field("target")).await?;
        Ok(sources
            .iter()
            .flat_map(|s| targets.iter().map(move |t| (s.clone(), t.clone())))
            .collect())
    }

    fn no_slots(&self) -> Unmet {
        let (source, target) = (self.field("source"), self.field("target"));
        format!("No slots match {source} → {target}.")
    }
}

/// The routes of `implementation` on `agent` and of the workflows it calls, over its bound
/// `dependencies`.
async fn declared(
    db: &PgPool,
    implementation: i64,
    agent: i64,
    dependencies: &Value,
) -> Result<Vec<Declared>, sqlx::Error> {
    let id = |value: &Value| value.as_str().and_then(|id| id.parse::<i64>().ok());
    let mut levels = vec![(implementation, Some(agent), dependencies)];
    let mut next = 0;
    while let Some(&(_, _, dependencies)) = levels.get(next) {
        next += 1;
        let bound = dependencies.as_object().into_iter().flatten();
        for entry in bound.flat_map(|(_, entries)| entries.as_array().into_iter().flatten()) {
            let agent = entry.get("agent").and_then(id);
            let actions = entry.get("actions").and_then(Value::as_object);
            for action in actions.into_iter().flat_map(|actions| actions.values()) {
                // Only what has dependencies moves things.
                if let (Some(implementation), Some(below)) = (
                    action.get("implementation").and_then(id),
                    action
                        .get("dependencies")
                        .filter(|below| below.as_object().is_some_and(|below| !below.is_empty())),
                ) {
                    levels.push((implementation, agent, below));
                }
            }
        }
    }
    let ids: Vec<i64> = levels.iter().map(|(id, ..)| *id).collect();
    let routes: std::collections::HashMap<i64, Value> = sqlx::query_as(
        "SELECT id, routes FROM facade_implementation WHERE id = ANY($1) AND routes IS NOT NULL",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let mut found = vec![];
    for (implementation, agent, dependencies) in levels {
        let Some(routes) = routes.get(&implementation).and_then(Value::as_array) else {
            continue;
        };
        let bindings = Bindings::of(dependencies, agent);
        found.extend(routes.iter().map(|route| Declared {
            bindings: bindings.clone(),
            route: route.clone(),
        }));
    }
    Ok(found)
}

/// Why a run cannot start: the routes nobody can carry along yet (untaught, stale, out of
/// reach), its own and those of the workflows it calls. Of a `multi` route one place is enough:
/// which it uses only the run knows.
pub async fn missing(
    db: &PgPool,
    implementation: i64,
    agent: i64,
    dependencies: &Value,
) -> Result<Vec<Unmet>, sqlx::Error> {
    let mut found = vec![];
    for route in declared(db, implementation, agent, dependencies).await? {
        if route.dispensable() {
            continue;
        }
        let (mut why, mut usable) = (None, false);
        for (source, target) in route.pairs(db).await? {
            match set_up_in(db, &route.bindings, route.field("mover"), &source, &target).await? {
                Ok(_) => {
                    usable = true;
                    break;
                }
                Err(unmet) => why = why.or(Some(unmet)),
            }
        }
        if !usable {
            let why = why.unwrap_or_else(|| route.no_slots());
            if !found.contains(&why) {
                found.push(why);
            }
        }
    }
    Ok(found)
}

/// The same routes for a dry run (`dependencyTree`): whether each is usable now, whether it keeps
/// the run from starting (`missing`), and else why its move will hold; a multi route per member.
pub async fn forecast(
    db: &PgPool,
    implementation: i64,
    agent: i64,
    dependencies: &Value,
) -> Result<Vec<Value>, sqlx::Error> {
    let mut found = vec![];
    for route in declared(db, implementation, agent, dependencies).await? {
        let (bindings, mover) = (&route.bindings, route.field("mover"));
        let pairs = route.pairs(db).await?;
        let mut taught = false;
        let (mut unmet, mut teach, mut checks) = (vec![], vec![], vec![]);
        for (source, target) in &pairs {
            let set_up = match set_up_in(db, bindings, mover, source, target).await? {
                Ok(set_up) => set_up,
                Err(reason) => {
                    unmet.push(reason);
                    teach.extend(teachable(db, bindings, mover, source, target).await?);
                    continue;
                }
            };
            taught = true;
            match clear(db, set_up).await? {
                Err(reason) => unmet.push(reason),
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
            unmet.push(route.no_slots());
        }
        found.push(json!({
            "key": route.field("key"),
            "mover": mover,
            "source": route.field("source"),
            "target": route.field("target"),
            "multi": route.flag("multi"),
            "missing": !taught && !route.dispensable(),
            "total": pairs.len(),
            "usable": pairs.len() - unmet.len().min(pairs.len()),
            "unmet": unmet,
            "teach": teach,
            "checks": checks,
        }));
    }
    Ok(found)
}
