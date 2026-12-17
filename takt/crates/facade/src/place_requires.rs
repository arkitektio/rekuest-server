//! Where a task's dependencies must be before it runs (RFC-2, `Implementation.place_requires`).
//!
//! `AT`: a bound thing is placed in a slot; `FILLED`: a slot is filled with a label. A slot is
//! named as a bound dependency's (`opentrons.tips`, `bench.holder`: a bench is a thing) or the
//! running agent's own (`self.tips`). A room owns no slots. What is unmet holds the task at its
//! time, with what a person should do; it is released once all is met. Places are reports, so
//! this never refuses.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;

#[derive(Debug, Deserialize)]
struct Requirement {
    kind: String,
    #[serde(default)]
    thing: Option<String>,
    owner: String,
    slot: String,
    #[serde(default)]
    label: Option<String>,
}

/// The first agent bound under each dependency key of a task's frozen `dependencies`.
pub(crate) fn bound(dependencies: &Value) -> HashMap<String, i64> {
    let mut found = HashMap::new();
    for (key, entries) in dependencies.as_object().into_iter().flatten() {
        let agent = entries
            .as_array()
            .and_then(|entries| entries.first())
            .and_then(|entry| entry.get("agent"))
            .and_then(id);
        if let Some(agent) = agent {
            found.insert(key.clone(), agent);
        }
    }
    found
}

fn id(value: &Value) -> Option<i64> {
    value
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| value.as_i64())
}

/// What a task's places are named over: its dependencies' agents, and the agent that runs it
/// (`self`).
#[derive(Debug, Default, Clone)]
pub struct Bindings {
    pub agents: HashMap<String, i64>,
    pub own: Option<i64>,
    /// Per dependency key, the agent a binding gave slot names for, and those names.
    pub slots: HashMap<String, (i64, SlotNames)>,
}

/// The implementation's slot names that mean another slot of the agent (`left` → `tray_a`).
pub type SlotNames = HashMap<String, String>;

impl Bindings {
    pub fn of(dependencies: &Value, own: Option<i64>) -> Self {
        let mut slots = HashMap::new();
        for (key, entries) in dependencies.as_object().into_iter().flatten() {
            let Some(entry) = entries.as_array().and_then(|entries| entries.first()) else {
                continue;
            };
            let names: SlotNames = entry
                .get("slots")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(name, slot)| Some((name.clone(), slot.as_str()?.to_owned())))
                .collect();
            if let (Some(agent), false) = (entry.get("agent").and_then(id), names.is_empty()) {
                slots.insert(key.clone(), (agent, names));
            }
        }
        Self {
            agents: bound(dependencies),
            own,
            slots,
        }
    }

    /// The slot of `agent` that `name` means under dependency `key`. The names were given for
    /// one agent: one bound in its stead (a person who took over) goes by the names as they are.
    pub fn slot_of(&self, key: &str, agent: i64, name: &str) -> String {
        match self.slots.get(key) {
            Some((given, names)) if *given == agent => renamed(names, name),
            _ => name.to_owned(),
        }
    }
}

/// `name` as `names` give it: itself, or a member of a renamed family (`rack[3]` with
/// `rack` → `positions` is `positions[3]`).
pub fn renamed(names: &SlotNames, name: &str) -> String {
    if let Some(slot) = names.get(name) {
        return slot.clone();
    }
    match name.split_once('[') {
        Some((family, member)) => match names.get(family) {
            Some(slot) => format!("{slot}[{member}"),
            None => name.to_owned(),
        },
        None => name.to_owned(),
    }
}

/// `"opentrons.tips"` → `Some(("opentrons", "tips"))`.
pub fn split(place: &str) -> Option<(&str, &str)> {
    place.split_once('.')
}

/// A slot as a person reads it, and its id.
#[derive(Debug, Clone)]
pub struct Found {
    pub id: i64,
    /// What it is called: `opentrons.tips`, `fake-ot2.tips`.
    pub name: String,
    /// Its own name: `tips`.
    pub slot: String,
    /// The agent or thing that owns it.
    pub owner: i64,
}

/// The slot `owner`/`name` names under `bindings`. `Ok(None)`: its dependency is unbound (an
/// optional one), so nothing is asked of it. `Err`: what a person should do.
pub async fn resolve(
    db: &PgPool,
    bindings: &Bindings,
    owner: &str,
    name: &str,
) -> Result<Result<Option<Found>, String>, sqlx::Error> {
    let agent = match owner {
        "self" => bindings.own,
        key => bindings.agents.get(key).copied(),
    };
    let Some(agent) = agent else {
        return Ok(Ok(None));
    };
    let slot = bindings.slot_of(owner, agent, name);
    let name = slot.as_str();
    let found: Option<i64> =
        sqlx::query_scalar("SELECT id FROM facade_slot WHERE agent_id = $1 AND name = $2")
            .bind(agent)
            .bind(name)
            .fetch_optional(db)
            .await?;
    Ok(match found {
        Some(id) => Ok(Some(Found {
            id,
            // `self` is no name a person knows.
            name: if owner == "self" {
                format!("{}.{name}", name_of(db, agent).await?)
            } else {
                format!("{owner}.{name}")
            },
            slot: name.to_owned(),
            owner: agent,
        })),
        None => Err(format!(
            "{} has no slot {name:?}.",
            name_of(db, agent).await?
        )),
    })
}

pub(crate) async fn name_of(db: &PgPool, agent: i64) -> Result<String, sqlx::Error> {
    Ok(
        sqlx::query_scalar("SELECT name FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_optional(db)
            .await?
            .unwrap_or_else(|| format!("agent {agent}")),
    )
}

/// What of `requirements` is unmet under `bindings`, as what a person should do. A requirement
/// on a dependency left unbound (an optional one) is skipped.
pub async fn unmet(
    db: &PgPool,
    requirements: &Value,
    bindings: &Bindings,
) -> Result<Vec<String>, sqlx::Error> {
    let Ok(requirements) = serde_json::from_value::<Vec<Requirement>>(requirements.clone()) else {
        return Ok(vec![]);
    };
    let mut unmet = vec![];
    for requirement in requirements {
        let slot = match resolve(db, bindings, &requirement.owner, &requirement.slot).await? {
            Ok(Some(slot)) => slot,
            Ok(None) => continue,
            Err(reason) => {
                unmet.push(reason);
                continue;
            }
        };
        match requirement.kind.as_str() {
            "AT" => {
                let Some(&thing) = requirement
                    .thing
                    .as_ref()
                    .and_then(|t| bindings.agents.get(t))
                else {
                    continue;
                };
                let state: Option<String> = sqlx::query_scalar(
                    "SELECT state FROM facade_placement WHERE agent_id = $1 AND slot_id = $2",
                )
                .bind(thing)
                .bind(slot.id)
                .fetch_optional(db)
                .await?;
                if state.as_deref() != Some("PLACED") {
                    let name = name_of(db, thing).await?;
                    unmet.push(match state.as_deref() {
                        Some("UNSURE") => format!(
                            "It is unsure whether {name} is in {}: look, and say so.",
                            slot.name
                        ),
                        _ => format!("Put {name} in {}.", slot.name),
                    });
                }
            }
            "FILLED" => {
                let label = requirement.label.unwrap_or_default();
                let filled: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM facade_occupancy
                                     WHERE slot_id = $1 AND emptied_at IS NULL AND lower(label) = lower($2))",
                )
                .bind(slot.id)
                .bind(&label)
                .fetch_one(db)
                .await?;
                if !filled {
                    unmet.push(format!("Fill {} with {label}.", slot.name));
                }
            }
            _ => {}
        }
    }
    Ok(unmet)
}

/// A task's [`Bindings`]: its frozen dependencies and agent.
pub async fn bindings_of(db: &PgPool, task: i64) -> Result<Option<Bindings>, sqlx::Error> {
    let row: Option<(Option<Value>, i64, Option<Value>)> =
        sqlx::query_as("SELECT dependencies, agent_id, taken_over FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_optional(db)
            .await?;
    Ok(row.map(|(dependencies, agent, taken)| {
        let mut bindings = Bindings::of(&dependencies.unwrap_or(Value::Null), Some(agent));
        let taken = taken.unwrap_or(Value::Null);
        for key in taken.as_object().into_iter().flat_map(|t| t.keys()) {
            if let Some(person) = crate::takeover::agent_for(&taken, key) {
                bindings.agents.insert(key.clone(), person);
            }
        }
        bindings
    }))
}

/// [`unmet`] for an existing task: its implementation's requirements over its bindings, and what
/// keeps it from setting off if it is a [`crate::carry`].
pub async fn unmet_for_task(db: &PgPool, task: i64) -> Result<Vec<String>, sqlx::Error> {
    let mut found = requirements_unmet(db, task).await?;
    found.extend(crate::carry::unmet_for_task(db, task).await?);
    Ok(found)
}

async fn requirements_unmet(db: &PgPool, task: i64) -> Result<Vec<String>, sqlx::Error> {
    let requirements: Option<Option<Value>> = sqlx::query_scalar(
        "SELECT i.place_requires FROM facade_task t
           JOIN facade_implementation i ON i.id = t.implementation_id WHERE t.id = $1",
    )
    .bind(task)
    .fetch_optional(db)
    .await?;
    let (Some(Some(requirements)), Some(bindings)) = (requirements, bindings_of(db, task).await?)
    else {
        return Ok(vec![]);
    };
    unmet(db, &requirements, &bindings).await
}

/// The people who must confirm a task's bookings and have not accepted.
pub async fn unconfirmed(db: &PgPool, task: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(u.first_name || ' ' || u.last_name, ' '), u.username)
           FROM facade_booking b
           JOIN facade_resource r ON r.id = b.resource_id
           JOIN facade_agent a ON a.id = r.agent_id
           JOIN authentikate_user u ON u.id = a.user_id
          WHERE b.task_id = $1 AND b.must_confirm AND b.answer IS DISTINCT FROM 'ACCEPTED'",
    )
    .bind(task)
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_slot_goes_by_the_name_its_binding_gives_it_for_that_agent_only() {
        let bindings = Bindings::of(
            &json!({"bench": [{"agent": "12", "actions": {},
                               "slots": {"left": "tray_a", "rack": "positions"}}]}),
            None,
        );
        assert_eq!(bindings.slot_of("bench", 12, "left"), "tray_a");
        assert_eq!(bindings.slot_of("bench", 12, "rack[3]"), "positions[3]");
        assert_eq!(bindings.slot_of("bench", 12, "right"), "right");
        // A person who took the bench over goes by the names as they are.
        assert_eq!(bindings.slot_of("bench", 13, "left"), "left");
    }
}
