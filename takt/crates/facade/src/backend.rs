//! The postman backend: resolve and persist tasks, then notify the agents (`facade/backend.py`).
//!
//! [`assign_with_status`] creates (or finds) the task of an assign and hands its `ASSIGN` to the
//! agent once the row is committed; the lifecycle controls ([`cancel`], [`interrupt`],
//! [`pause`], [`resume`]) are the request phase of a two-phase op, resolved when the executing
//! agent confirms; [`bounce`], [`kick`], [`block`], [`unblock`] and [`collect`] address agents.
//!
//! Errors carry the Python server's messages: [`BackendError::Refused`] is its `ValueError` /
//! `DoesNotExist`, [`BackendError::Forbidden`] its `PermissionError`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::{PgConnection, PgPool};
use tracing::Instrument;

use rekuest_core::inputs::{ActionDemandInputModel, ArgPortInputModel, StateDemandInputModel};
use rekuest_core::pyjson;
use rekuest_core::values::validate_assignment_args;

use crate::caller_context::CallerContext;
use crate::context::Context;
use crate::demands::{unmet_action_demand, unmet_state_demand, with_arg_names};
use crate::higher_order::{build_lower_args, build_lower_dependencies};
use crate::holds::{self, HeldChild};
use crate::messages::{Assign, AssignPrompt, StateRequirement, ToAgent};
use crate::persist::transitions::{insert_event, NewEvent};
use crate::place_requires::Names;
use crate::provenance::canonical::args_hash;
use crate::provenance::{assigner, mint_token, Executor, MintError, MintTask, Root, WITH_ROOT};
use crate::{signals, transport};

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// A refusal: bad input, an unknown target, a task already terminal (`ValueError`,
    /// `DoesNotExist`).
    #[error("{0}")]
    Refused(String),
    /// Not the caller's to do (`PermissionError`).
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    Database(#[from] sqlx::Error),
}

impl From<MintError> for BackendError {
    fn from(e: MintError) -> Self {
        BackendError::Refused(e.0)
    }
}

pub type BackendResult<T> = Result<T, BackendError>;

/// `Model.DoesNotExist`'s message.
fn does_not_exist(model: &str) -> BackendError {
    BackendError::Refused(format!("{model} matching query does not exist."))
}

/// A row that must exist: `.get()`.
fn get<T>(row: Option<T>, model: &str) -> BackendResult<T> {
    row.ok_or_else(|| does_not_exist(model))
}

/// An id off the wire, as Django's integer field reads it.
pub fn parse_id(value: &str) -> BackendResult<i64> {
    value.trim().parse().map_err(|_| {
        BackendError::Refused(format!(
            "Field 'id' expected a number but got {}.",
            pyjson::repr_str(value)
        ))
    })
}

/// A hook of an assign (`HookInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookInput {
    /// `HookKind`: `INIT` or `CLEANUP`.
    pub kind: String,
    pub hash: String,
}

/// An agent a dependency is mapped to (`MappedAgentInputModel`). `dependencies` are the
/// overwrites one level down: for the dependencies of what is bound on this agent.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct MappedAgentInput {
    pub key: String,
    pub agent: String,
    #[serde(default)]
    pub dependencies: Vec<ResolvedDependencyInput>,
    /// Its slots under other names than the implementation's (`SlotNameInputModel`).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub slots: Vec<SlotNameInput>,
    /// Its actions, states and locks under other names than the implementation's.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub actions: Vec<ActionNameInput>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub states: Vec<StateNameInput>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub locks: Vec<LockNameInput>,
    /// The arguments of its actions under other names than the implementation passes.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub args: Vec<ArgNameInput>,
}

/// A slot of the bound agent under the name the implementation uses (`left` → `tray_a`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlotNameInput {
    pub name: String,
    pub slot: String,
}

/// An action of the bound agent, by its key, for the method the implementation calls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionNameInput {
    pub name: String,
    pub action: String,
}

/// A state of the bound agent, by its key or interface, for the name the implementation reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateNameInput {
    pub name: String,
    pub state: String,
}

/// A lock of the bound agent, by its key, for the name the implementation asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockNameInput {
    pub name: String,
    pub lock: String,
}

/// An argument of the action bound to `method`, for the name the implementation passes it by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArgNameInput {
    pub method: String,
    pub name: String,
    pub arg: String,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// The names `overwrite` gives `agent`.
fn names_of(overwrite: Option<&ResolvedDependencyInput>, agent: i64) -> Names {
    let Some(mapped) = overwrite
        .filter(|overwrite| !overwrite.auto_resolve)
        .and_then(|overwrite| {
            overwrite
                .mapped_agents
                .iter()
                .find(|mapped| mapped.agent.trim() == agent.to_string())
        })
    else {
        return Names::default();
    };
    let pairs = |pairs: Vec<(&String, &String)>| -> HashMap<String, String> {
        pairs
            .into_iter()
            .map(|(name, to)| (name.clone(), to.clone()))
            .collect()
    };
    let mut args: HashMap<String, HashMap<String, String>> = HashMap::new();
    for given in &mapped.args {
        args.entry(given.method.clone())
            .or_default()
            .insert(given.name.clone(), given.arg.clone());
    }
    Names {
        args,
        slots: pairs(mapped.slots.iter().map(|n| (&n.name, &n.slot)).collect()),
        actions: pairs(
            mapped
                .actions
                .iter()
                .map(|n| (&n.name, &n.action))
                .collect(),
        ),
        states: pairs(mapped.states.iter().map(|n| (&n.name, &n.state)).collect()),
        locks: pairs(mapped.locks.iter().map(|n| (&n.name, &n.lock)).collect()),
    }
}

/// The names a dependency declares of one kind: its action methods, its states, its locks.
fn declared(list: &Value, field: Option<&str>) -> Vec<String> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| match field {
            Some(field) => item.get(field).and_then(Value::as_str),
            None => item.as_str(),
        })
        .map(str::to_owned)
        .collect()
}

/// Refuse a name a binding gives that the dependency never uses: a typo would go unnoticed.
fn names_declared(dependency: &DependencyRow, names: &Names, agent: i64) -> BackendResult<()> {
    let kinds = [
        (
            "action",
            &names.actions,
            declared(&dependency.action_demands, Some("key")),
        ),
        (
            "state",
            &names.states,
            declared(&dependency.state_demands, Some("key")),
        ),
        (
            "lock",
            &names.locks,
            declared(dependency.locks.as_ref().unwrap_or(&Value::Null), None),
        ),
    ];
    for (kind, given, known) in kinds {
        if let Some(name) = given.keys().find(|name| !known.contains(name)) {
            return Err(BackendError::Refused(format!(
                "Dependency {}: it uses no {kind} {name:?}, so agent {agent} cannot be given one by that name",
                dependency.key
            )));
        }
    }
    for (method, args) in &names.args {
        let known = dependency
            .action_demands
            .as_array()
            .into_iter()
            .flatten()
            .find(|demand| demand.get("key").and_then(Value::as_str) == Some(method))
            .and_then(|demand| demand.pointer("/demand/arg_matches"))
            .map(|matches| declared(matches, Some("key")))
            .unwrap_or_default();
        if let Some(name) = args.keys().find(|name| !known.contains(name)) {
            return Err(BackendError::Refused(format!(
                "Dependency {}: {method:?} is passed no argument {name:?}, so agent {agent} cannot be given one by that name",
                dependency.key
            )));
        }
    }
    Ok(())
}

/// `args`, each under the name `names` gives it.
pub(crate) fn with_names(
    args: &Map<String, Value>,
    names: &HashMap<String, String>,
) -> BackendResult<Map<String, Value>> {
    let mut named = Map::new();
    for (key, value) in args {
        let key = names.get(key).unwrap_or(key);
        if named.insert(key.clone(), value.clone()).is_some() {
            return Err(BackendError::Refused(format!(
                "Two arguments of this call would both be {key:?} for the agent it goes to."
            )));
        }
    }
    Ok(named)
}

/// The caller's resolution of one dependency (`ResolvedDependencyInputModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedDependencyInput {
    pub key: String,
    #[serde(default)]
    pub mapped_agents: Vec<MappedAgentInput>,
    #[serde(default)]
    pub auto_resolve: bool,
}

/// What an assign asks for (`AssignInputModel`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssignInput {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub dependency: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub implementation: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub action_hash: Option<String>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub interface: Option<String>,
    #[serde(default)]
    pub hooks: Option<Vec<HookInput>>,
    #[serde(default)]
    pub args: Map<String, Value>,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub parent_step: Option<i64>,
    #[serde(default)]
    pub call_key: Option<String>,
    #[serde(default)]
    pub capture: Option<bool>,
    #[serde(default)]
    pub dependencies: Option<Vec<ResolvedDependencyInput>>,
    #[serde(default)]
    pub step: Option<bool>,
    #[serde(default)]
    pub not_before: Option<DateTime<Utc>>,
    /// `ASK` or `AUTO`: whether the children agents ask for under this run wait for a person.
    /// Read on a root only; a child takes its parent's.
    #[serde(default)]
    pub policy: Option<String>,
    /// What to do with the task should its agent be lost while it runs (see [`lost_policy`]).
    #[serde(default)]
    pub on_lost: Option<String>,
    /// How often the task may be sent again (resumed or restarted) before it ends LOST after
    /// all. Unset, the server's own limit applies.
    #[serde(default)]
    pub max_resumes: Option<i32>,
    /// Which agent runs it when several could (see [`turn`]). Only for this call: what it calls
    /// says so itself.
    #[serde(default)]
    pub balance: Option<String>,
    /// Why the agent asking for this child wants it run: shown to whoever decides a held child.
    #[serde(default)]
    pub prompt: Option<AssignPrompt>,
    /// What the agent's state must hold for the task to run. Validated against the chosen
    /// agent's states, refused for an agent that does not say it tests them, stored on the task
    /// and sent with every dispatch of it.
    #[serde(default)]
    pub state_requires: Option<Vec<StateRequirement>>,
    /// The space (of the caller's organization) a root run is started in: where a client draws
    /// the action's overlay. Only a UI reads it (`Task.space`); a child's is ignored.
    #[serde(default)]
    pub space: Option<String>,
    /// Where in a trace the assign was made, as a W3C `traceparent` (an agent's
    /// `ASSIGN_REQUEST` names it). Unset, a child continues its parent's, and a root the trace
    /// its request arrived in.
    #[serde(default)]
    pub traceparent: Option<String>,
    /// How long the task is expected to take, in seconds (`Task.duration_seconds`). Unset on a
    /// scheduled task, the implementation's estimate, else an hour.
    #[serde(default)]
    pub duration_seconds: Option<i64>,
    /// How long before `not_before` a scheduled task reminds (`Task.remind_before_seconds`);
    /// unset, [`crate::reminders::DEFAULT_LEAD_SECONDS`], 0 never.
    #[serde(default)]
    pub remind_before_seconds: Option<i64>,
    /// What the task occupies while it runs, booked for its time (see [`crate::bookings`]).
    #[serde(default)]
    pub resources: Option<Vec<crate::bookings::Resource>>,
    /// `NOW_ONLY` (default) or `ALLOW_SCHEDULE`: what a task to run now does when a thing it
    /// books is taken.
    #[serde(default)]
    pub schedule_policy: Option<String>,
    /// What signals do to the task (see [`crate::task_triggers`]).
    #[serde(default)]
    pub triggers: Option<Vec<crate::task_triggers::TaskTriggerInput>>,
    /// A preview, not history: hidden from task lists, and deleted a while after its run is over
    /// (see [`crate::retention`]). What an ephemeral task calls is ephemeral too.
    #[serde(default)]
    pub ephemeral: Option<bool>,
    /// A child the server makes itself (an init hook, a trigger's run): never held. With
    /// `policy`, it runs under that instead of its parent's. Not on the wire.
    #[serde(skip)]
    pub unheld: bool,
}

impl AssignInput {
    /// The reference the caller gave, if it gave one. An empty string is none: a client that
    /// always fills the field would otherwise have every assign answered with its first task.
    pub fn reference(&self) -> Option<&str> {
        self.reference.as_deref().filter(|r| !r.is_empty())
    }
}

/// What fired a task, server-internally (`assign_with_status`'s keyword arguments).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AssignOrigin {
    pub schedule: Option<i64>,
    pub signal: Option<i64>,
    pub trigger: Option<i64>,
    pub trigger_depth: i16,
}

/// The task an assign created or found.
#[derive(Debug, Clone, PartialEq)]
pub struct Assigned {
    pub task: i64,
    pub reference: String,
    /// False for a resend: the task already existed.
    pub created: bool,
}

// ---------------------------------------------------------------------------------------------
// availability and resolution
// ---------------------------------------------------------------------------------------------

/// The earliest heartbeat that still counts as live (`liveness.live_agent_q`).
fn live_cutoff(ctx: &Context) -> DateTime<Utc> {
    Utc::now()
        - chrono::Duration::from_std(ctx.settings.agent_stale_after)
            .unwrap_or(chrono::Duration::MAX)
}

/// The role that holds every other (`rekuest.contract.ADMIN`).
pub const ADMIN_ROLE: &str = "rekuest_admin";

/// The role that plans for others (`rekuest.contract.COORDINATOR`): schedules tasks on their
/// agents, reassigns and reschedules their tasks.
pub const COORDINATOR_ROLE: &str = "rekuest_coordinator";

/// Whether the principal may plan for others: a coordinator, or an admin.
pub(crate) fn coordinates(principal: &CallerContext) -> bool {
    principal
        .roles
        .iter()
        .any(|role| role == COORDINATOR_ROLE || role == ADMIN_ROLE)
}

/// Whether `at` is in the future: the task is scheduled, not run now.
pub(crate) fn scheduled_for(at: Option<DateTime<Utc>>) -> bool {
    at.is_some_and(|at| at > Utc::now())
}

/// `agent_available_q` over `facade_agent a`, the cutoff bound as `$1`: a live websocket, or any
/// webhook, human or thing agent (which never set `connected`/`last_seen`).
const AVAILABLE: &str =
    "(a.kind IN ('WEBHOOK', 'HUMAN', 'THING') OR (a.connected AND a.last_seen > $1))";

/// What a resolver may pick on its own: never a person, who takes work only when named, and
/// never a blocked agent (a blocked webhook has no connection to lose).
const PICKABLE: &str = "(NOT a.blocked AND (a.kind = 'WEBHOOK'
        OR (a.kind <> 'HUMAN' AND a.connected AND a.last_seen > $1)))";

/// How busy `facade_agent a` is: the open tasks it has now. Not one that waits for a decision
/// or its time, nor one that waits for what it called: a workflow does little itself.
const LOAD: &str = "(SELECT count(*) FROM facade_task busy
      WHERE busy.agent_id = a.id AND busy.is_done = false AND busy.latest_event_kind <> 'HELD'
        AND (busy.not_before IS NULL OR busy.not_before <= now())
        AND NOT EXISTS (SELECT 1 FROM facade_task called
                         WHERE called.parent_id = busy.id AND called.is_done = false))";

/// When implementation `i` was last given a task: whose turn is longest ago goes next.
const LAST_GIVEN: &str = "(SELECT max(given.created_at) FROM facade_task given
      WHERE given.implementation_id = i.id) ASC NULLS FIRST";

/// What `balance` orders the implementations `i` on agents `a` by, to pick the first. Equals are
/// ordered at random, so idle agents share what comes at once.
fn turn(balance: Option<&str>) -> BackendResult<String> {
    let by = match balance.filter(|b| !b.is_empty()) {
        None | Some("LEAST_BUSY") => LOAD,
        Some("ROUND_ROBIN") => LAST_GIVEN,
        Some("RANDOM") => return Ok("random()".into()),
        Some(other) => {
            return Err(BackendError::Refused(format!(
                "balance is LEAST_BUSY, ROUND_ROBIN or RANDOM, not {other:?}."
            )))
        }
    };
    Ok(format!("{by}, random()"))
}

/// Whether an agent can receive work (`agent_is_available`).
pub async fn agent_is_available(ctx: &Context, agent: i64) -> BackendResult<bool> {
    let available: Option<bool> = sqlx::query_scalar(&format!(
        "SELECT {AVAILABLE} FROM facade_agent a WHERE a.id = $2"
    ))
    .bind(live_cutoff(ctx))
    .bind(agent)
    .fetch_optional(&ctx.db)
    .await?;
    get(available, "Agent")
}

/// An action, as the columns of [`ACTION`] and [`TARGET`] name it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ActionRow {
    #[sqlx(rename = "action_id")]
    pub id: i64,
    #[sqlx(rename = "action_name")]
    pub name: String,
    #[sqlx(rename = "action_hash")]
    pub hash: String,
    #[sqlx(rename = "action_args")]
    pub args: Value,
    /// Whether it matters which agent runs it: it reads or changes that agent's state.
    pub stateful: bool,
}

/// How the refusal of a stateful action assigned by itself begins: a caller tells it by this.
pub(crate) const STATEFUL_NEEDS_AGENT: &str = "A stateful action is assigned to a named agent";

/// What every refusal of a dependency that would let a stateful action run on one of several
/// agents starts with. Its own text: the answer is to bind the dependency, not to name a target.
pub(crate) const STATEFUL_BINDS_ONE: &str = "A stateful action is bound to one agent";

/// The actions a dependency's demands name outright, by hash.
fn demanded_hashes(action_demands: &Value) -> Vec<String> {
    let mut hashes: Vec<String> = action_demands
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|slot| slot.get("demand")?.get("hash")?.as_str())
        .filter(|hash| !hash.is_empty())
        .map(str::to_owned)
        .collect();
    hashes.sort();
    hashes.dedup();
    hashes
}

/// A stateful action reads or changes the state of the agent that runs it, so it matters which
/// agent that is: an assign names it (an implementation, or an agent and its interface), also
/// when a single agent offers the action today. Naming only the action is refused.
fn names_its_agent(action: &ActionRow) -> BackendResult<()> {
    if action.stateful {
        return Err(BackendError::Refused(format!(
            "{STATEFUL_NEEDS_AGENT}: {} reads or changes the state of the agent that runs it, so it is not run on whichever agent offers it. Name an implementation, or an agent and its interface.",
            action.name
        )));
    }
    Ok(())
}

/// An implementation and what an assign asks of its agent, read together. Never kept: whether
/// an agent is there, or blocked, is only true of the moment it was read in.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ImplementationRow {
    pub id: i64,
    pub interface: String,
    pub action_id: i64,
    pub agent_id: i64,
    pub higher_order_for_id: Option<i64>,
    pub higher_order_config: Value,
    pub code_hash: Option<String>,
    pub place_requires: Option<Value>,
    pub has_dependencies: bool,
    pub needs_token: bool,
    pub provenance_audience: Option<Value>,
    pub agent_kind: String,
    /// Whether the agent can receive work now (`agent_is_available`).
    pub agent_available: bool,
    pub agent_blocked: bool,
    pub agent_sub: String,
    pub agent_client_id: String,
}

impl ImplementationRow {
    /// Whether its agent can be given a task (see [`agent_can_take`]).
    fn can_take(&self, later: bool) -> BackendResult<()> {
        let can = if later {
            !self.agent_blocked
        } else {
            self.agent_available
        };
        can.then_some(())
            .ok_or_else(|| BackendError::Refused(NOT_AVAILABLE.into()))
    }

    /// What the provenance token says of who runs `action`.
    fn executor(&self, action: &ActionRow) -> Executor {
        Executor {
            needs_token: self.needs_token,
            audience: self.provenance_audience.clone(),
            agent_sub: self.agent_sub.clone(),
            agent_client_id: self.agent_client_id.clone(),
            action_id: action.id,
            action_hash: action.hash.clone(),
            action_name: action.name.clone(),
        }
    }
}

/// What an assign runs: an implementation and its action, in one query.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct Target {
    #[sqlx(flatten)]
    pub action: ActionRow,
    #[sqlx(flatten)]
    pub implementation: ImplementationRow,
}

const ACTION: &str = "ac.id AS action_id, ac.name AS action_name, ac.hash AS action_hash, \
                      ac.args AS action_args, ac.stateful";

/// The columns of a [`Target`] over [`TARGET_FROM`], the live cutoff bound as `$1`.
fn target_columns() -> String {
    format!(
        "{ACTION}, i.id, i.interface, i.agent_id, i.higher_order_for_id, i.higher_order_config,
         i.code_hash, i.place_requires, i.needs_token, i.provenance_audience,
         EXISTS (SELECT 1 FROM facade_dependency d WHERE d.implementation_id = i.id) AS has_dependencies,
         a.kind AS agent_kind, a.blocked AS agent_blocked,
         COALESCE({AVAILABLE}, false) AS agent_available,
         u.sub AS agent_sub, c.client_id AS agent_client_id"
    )
}

const TARGET_FROM: &str = "facade_implementation i
    JOIN facade_action ac ON ac.id = i.action_id
    JOIN facade_agent a ON a.id = i.agent_id
    JOIN authentikate_user u ON u.id = a.user_id
    JOIN authentikate_client c ON c.id = a.client_id";

/// An action, as an assign names it.
#[derive(Debug, Clone, Copy)]
enum NamedAction<'a> {
    Id(i64),
    /// Its contract: every action of the organization with this hash.
    Hash(&'a str),
}

impl NamedAction<'_> {
    /// The condition on `ac`, its id or hash bound at `$at`, the organization at `$organization`.
    fn condition(&self, at: u8, organization: u8) -> String {
        match self {
            NamedAction::Id(_) => format!("ac.id = ${at}"),
            NamedAction::Hash(_) => {
                format!("ac.hash = ${at} AND ac.organization_id = ${organization}")
            }
        }
    }
}

pub(crate) async fn action_row(db: &PgPool, id: i64) -> BackendResult<ActionRow> {
    get(
        sqlx::query_as(&format!(
            "SELECT {ACTION} FROM facade_action ac WHERE ac.id = $1"
        ))
        .bind(id)
        .fetch_optional(db)
        .await?,
        "Action",
    )
}

/// The action itself: to say why nothing can run it.
async fn named_action(
    ctx: &Context,
    action: NamedAction<'_>,
    organization: i64,
) -> BackendResult<ActionRow> {
    match action {
        NamedAction::Id(id) => action_row(&ctx.db, id).await,
        NamedAction::Hash(hash) => get(
            sqlx::query_as(&format!(
                "SELECT {ACTION} FROM facade_action ac WHERE {} ORDER BY ac.id LIMIT 1",
                action.condition(1, 2)
            ))
            .bind(hash)
            .bind(organization)
            .fetch_optional(&ctx.db)
            .await?,
            "Action",
        ),
    }
}

/// An implementation with its action, by id.
pub(crate) async fn target(ctx: &Context, implementation: i64) -> BackendResult<Target> {
    get(
        sqlx::query_as(&format!(
            "SELECT {} FROM {TARGET_FROM} WHERE i.id = $2",
            target_columns()
        ))
        .bind(live_cutoff(ctx))
        .bind(implementation)
        .fetch_optional(&ctx.db)
        .await?,
        "Implementation",
    )
}

pub(crate) async fn implementation_row(ctx: &Context, id: i64) -> BackendResult<ImplementationRow> {
    Ok(target(ctx, id).await?.implementation)
}

/// The implementation of `action` that should take `args`: of those whose agent is available and
/// whose `Fits` hold, the first by `turn` ([`turn`]); then one that cannot be tested
/// yet because no service has described the object, which refuses it itself if it must. Refused
/// when everyone who could be asked says no.
///
/// Args held in one agent's memory go to that agent.
async fn available_target(
    ctx: &Context,
    action: NamedAction<'_>,
    organization: i64,
    args: &Map<String, Value>,
    turn: &str,
) -> BackendResult<Target> {
    #[derive(sqlx::FromRow)]
    struct Best {
        #[sqlx(flatten)]
        target: Target,
        fits: i32,
        source: Option<String>,
    }
    let holder = holder_of(ctx, organization, args).await?;
    let sql = format!(
        "SELECT {}, COALESCE(fit.verdict, 0) AS fits, fit.source
           FROM {TARGET_FROM}
           LEFT JOIN LATERAL (
             SELECT CASE WHEN known.descriptors IS NULL THEN 1
                         WHEN COALESCE(jsonb_path_match(known.descriptors, f.compiled_jsonpath::jsonpath,
                                                        jsonb_build_object('agent', COALESCE(a.hardware, '{{}}'::jsonb)),
                                                        true), false) THEN 0
                         ELSE 2 END AS verdict,
                    f.source
               FROM facade_implementationfit f
               JOIN facade_argport p ON p.action_id = i.action_id AND p.parent_id IS NULL AND p.key = f.port_key
               LEFT JOIN facade_objectdescriptors known
                      ON known.organization_id = $2 AND known.identifier = p.identifier
                     AND known.object = COALESCE($3::jsonb -> f.port_key ->> 'object', $3::jsonb ->> f.port_key)
              WHERE f.implementation_id = i.id
              ORDER BY verdict DESC LIMIT 1
           ) fit ON true
          WHERE {} AND {PICKABLE} AND ($4::bigint IS NULL OR i.agent_id = $4)
          ORDER BY fits, {turn} LIMIT 1",
        target_columns(),
        action.condition(5, 2),
    );
    let query = sqlx::query_as(&sql)
        .bind(live_cutoff(ctx))
        .bind(organization)
        .bind(Value::Object(args.clone()))
        .bind(holder);
    let query = match action {
        NamedAction::Id(id) => query.bind(id),
        NamedAction::Hash(hash) => query.bind(hash),
    };
    let best: Option<Best> = query.fetch_optional(&ctx.db).await?;
    let Some(best) = best else {
        let action = named_action(ctx, action, organization).await?;
        names_its_agent(&action)?;
        return Err(BackendError::Refused(match holder {
            Some(holder) => format!(
                "Agent {holder} holds the object in its memory, and cannot run {} right now",
                action.name
            ),
            None => {
                let away = offered_by(ctx, action.id).await?;
                if away.is_empty() {
                    format!("No active implementation found for action {}", action.name)
                } else {
                    format!(
                        "No active implementation found for action {}: {} would run it, but can take no work right now",
                        action.name,
                        away.join(", ")
                    )
                }
            }
        }));
    };
    names_its_agent(&best.target.action)?;
    if best.fits == 2 {
        return Err(BackendError::Refused(format!(
            "No available agent can handle this for action {}: {}",
            best.target.action.name,
            best.source.unwrap_or_default()
        )));
    }
    Ok(best.target)
}

/// The names of agents with an implementation of `action`, for a refusal: whom to start.
async fn offered_by(ctx: &Context, action: i64) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT a.name FROM facade_agent a
          WHERE EXISTS (SELECT 1 FROM facade_implementation i
                         WHERE i.agent_id = a.id AND i.action_id = $1)
          ORDER BY a.last_seen DESC NULLS LAST, a.id LIMIT 3",
    )
    .bind(action)
    .fetch_all(&ctx.db)
    .await
}

/// The one agent that can be given `args`, when something in them is held in its memory.
async fn holder_of(
    ctx: &Context,
    organization: i64,
    args: &Map<String, Value>,
) -> BackendResult<Option<i64>> {
    match crate::drawers::holders(&ctx.db, organization, args).await?[..] {
        [] => Ok(None),
        [holder] => Ok(Some(holder)),
        ref holders => Err(BackendError::Refused(format!(
            "The objects are in the memory of different agents ({holders:?}): none can be given all of them"
        ))),
    }
}

const NOT_AVAILABLE: &str = "Agent is not available (not connected, and not a webhook agent)";

/// Whether `agent` can be given a task: now, it must be available; for later, it need only
/// exist and not be blocked (it is checked again when due).
pub(crate) async fn agent_can_take(ctx: &Context, agent: i64, later: bool) -> BackendResult<bool> {
    if !later {
        return agent_is_available(ctx, agent).await;
    }
    let blocked: Option<bool> =
        sqlx::query_scalar("SELECT blocked FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_optional(&ctx.db)
            .await?;
    Ok(!get(blocked, "Agent")?)
}

/// The implementation of `action` on `agent`: what "this action, on that agent" names. An action
/// (or its hash) given together with an agent is a named target, also for a stateful action.
async fn target_on(
    ctx: &Context,
    action: NamedAction<'_>,
    organization: i64,
    agent: i64,
    later: bool,
) -> BackendResult<Target> {
    let sql = format!(
        "SELECT {} FROM {TARGET_FROM}
          WHERE {} AND i.agent_id = $2 AND i.higher_order_for_id IS NULL
          ORDER BY i.id LIMIT 1",
        target_columns(),
        action.condition(3, 4),
    );
    let query = sqlx::query_as(&sql).bind(live_cutoff(ctx)).bind(agent);
    let query = match action {
        NamedAction::Id(id) => query.bind(id),
        NamedAction::Hash(hash) => query.bind(hash).bind(organization),
    };
    let found: Option<Target> = query.fetch_optional(&ctx.db).await?;
    let Some(target) = found else {
        let action = named_action(ctx, action, organization).await?;
        return Err(BackendError::Refused(format!(
            "Agent {agent} has no implementation of {}",
            action.name
        )));
    };
    target.implementation.can_take(later)?;
    Ok(target)
}

/// The implementation of `action` on `agent`, for a task that is given to another agent.
pub(crate) async fn implementation_on(
    ctx: &Context,
    action: &ActionRow,
    organization: i64,
    agent: i64,
    later: bool,
) -> BackendResult<ImplementationRow> {
    let action = NamedAction::Id(action.id);
    Ok(target_on(ctx, action, organization, agent, later)
        .await?
        .implementation)
}

/// What one of the direct target forms names (`resolve_direct_target`).
/// Precedence: action (with an agent: that agent's implementation of it) → implementation →
/// action_hash (likewise) → agent+interface. A stateful action named without an agent is refused.
/// A named agent of a scheduled assign need not be online now; one picked for the caller must.
async fn resolve_direct_target(
    ctx: &Context,
    input: &AssignInput,
    organization: i64,
    turn: &str,
) -> BackendResult<Target> {
    fn named(given: &Option<String>) -> Option<&str> {
        given.as_deref().filter(|g| !g.is_empty())
    }
    let later = scheduled_for(input.not_before);
    let action = match (
        named(&input.action),
        named(&input.implementation),
        named(&input.action_hash),
    ) {
        (Some(id), _, _) => NamedAction::Id(parse_id(id)?),
        (None, None, Some(hash)) => NamedAction::Hash(hash),
        (None, implementation, None) | (None, implementation @ Some(_), _) => {
            let target = match implementation {
                Some(id) => target(ctx, parse_id(id)?).await?,
                None => match (named(&input.agent), named(&input.interface)) {
                    (Some(agent), Some(interface)) => {
                        target_called(ctx, parse_id(agent)?, interface).await?
                    }
                    _ => return Err(BackendError::Refused(
                        "You need to provide an action, action_hash, implementation, or agent+interface to create an assignment for an agent".into(),
                    )),
                },
            };
            // A higher-order wrapper's agent is checked by the higher-order path.
            if target.implementation.higher_order_for_id.is_none() {
                target.implementation.can_take(later)?;
            }
            return Ok(target);
        }
    };
    match named(&input.agent) {
        Some(agent) => target_on(ctx, action, organization, parse_id(agent)?, later).await,
        None => available_target(ctx, action, organization, &input.args, turn).await,
    }
}

/// What `agent` offers as `interface`.
async fn target_called(ctx: &Context, agent: i64, interface: &str) -> BackendResult<Target> {
    get(
        sqlx::query_as(&format!(
            "SELECT {} FROM {TARGET_FROM} WHERE i.agent_id = $2 AND i.interface = $3",
            target_columns()
        ))
        .bind(live_cutoff(ctx))
        .bind(agent)
        .bind(interface)
        .fetch_optional(&ctx.db)
        .await?,
        "Implementation",
    )
}

/// The task a child is asked for under, as an assign needs it: read once.
#[derive(Debug, Clone, sqlx::FromRow)]
struct ParentRow {
    id: i64,
    root_id: Option<i64>,
    policy: String,
    ephemeral: bool,
    traceparent: Option<String>,
    /// The dependencies frozen when it was assigned.
    dependencies: Option<Value>,
    /// The dependencies a person took over for the rest of the run.
    taken_over: Option<Value>,
    #[sqlx(flatten)]
    root: Root,
}

async fn parent_row(db: &PgPool, parent: i64) -> Result<Option<ParentRow>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{WITH_ROOT}
         SELECT t.id, t.root_id, t.policy, t.ephemeral, t.traceparent, t.dependencies,
                t.taken_over, root.*
           FROM facade_task t CROSS JOIN root WHERE t.id = $1"
    ))
    .bind(parent)
    .fetch_optional(db)
    .await
}

/// The target and its dependencies from the parent's frozen dependency snapshot
/// (`resolve_dependency_target`): a dependency keeps hitting the agents bound when the parent
/// was assigned, each call the first by `turn` of those that can receive work right now. Only `holder` can be given what is
/// in its memory. With it, the names the binding gives the call's arguments.
async fn resolve_dependency_target(
    ctx: &Context,
    parent: Option<&ParentRow>,
    dependency: &str,
    method: Option<&str>,
    holder: Option<i64>,
    turn: &str,
) -> BackendResult<(Target, Value, HashMap<String, String>)> {
    let Some(method) = method.filter(|m| !m.is_empty()) else {
        return Err(BackendError::Refused(
            "Method key must be provided when assigning to a dependency".into(),
        ));
    };
    let Some(parent) = parent else {
        return Err(BackendError::Refused(
            "Dependency assignments must have a parent task".into(),
        ));
    };
    let dependencies = parent.dependencies.as_ref().unwrap_or(&Value::Null);
    // A person took it over for the rest of the run.
    let taken = parent.taken_over.as_ref();
    if let Some(person) = taken.and_then(|t| crate::takeover::agent_for(t, dependency)) {
        let implementation =
            crate::takeover::implementation(&ctx.db, parent.id, dependency, method, person).await?;
        let target = target(ctx, implementation).await?;
        return Ok((target, json!({}), HashMap::new()));
    }
    let Some(entries) = dependencies.get(dependency) else {
        let bound: Vec<&String> = dependencies
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
            .collect();
        return Err(BackendError::Refused(format!(
            "Dependency {dependency} not found in parent task dependencies. It has {bound:?}"
        )));
    };
    let entries: Vec<&Value> = entries
        .as_array()
        .map(|e| e.iter().collect())
        .unwrap_or_default();
    let agent_of = |entry: &Value| entry.get("agent").and_then(|a| py_str(a).parse().ok());
    let mut bound: Vec<(i64, &Value)> = entries
        .into_iter()
        .filter_map(|entry| Some((agent_of(entry)?, entry)))
        .collect();
    if let Some(holder) = holder {
        bound.retain(|(id, _)| *id == holder);
        if bound.is_empty() {
            return Err(BackendError::Refused(format!(
                "Agent {holder} holds the object in its memory, and dependency {dependency} is not bound to it"
            )));
        }
    }
    let nobody = || {
        BackendError::Refused(format!(
            "No agent resolved for dependency {dependency} is available right now"
        ))
    };
    // Bound to one agent, as most are, that agent's row comes with its implementation's below.
    let several = bound.len();
    if several > 1 {
        let implementation_of = |entry: &Value| -> Option<i64> {
            let bound = entry.get("actions")?.get(method)?;
            py_str(bound.get("implementation")?).parse().ok()
        };
        let offered: Vec<i64> = bound
            .iter()
            .filter_map(|(_, entry)| implementation_of(entry))
            .collect();
        // An agent that came back without the action since is passed over like an absent one.
        let picked: Option<i64> = sqlx::query_scalar(&format!(
            "SELECT i.id FROM facade_implementation i JOIN facade_agent a ON a.id = i.agent_id
              WHERE i.id = ANY($2) AND {AVAILABLE} AND NOT a.blocked
              ORDER BY {turn} LIMIT 1"
        ))
        .bind(live_cutoff(ctx))
        .bind(&offered)
        .fetch_optional(&ctx.db)
        .await?;
        // A method none of them has is told as such below.
        if !offered.is_empty() {
            bound.retain(|(_, entry)| picked.is_some() && implementation_of(entry) == picked);
        }
    }
    let Some((_, chosen)) = bound.first() else {
        return Err(nobody());
    };
    let Some(actions) = chosen.get("actions") else {
        return Err(BackendError::Refused(format!(
            "Dependency {dependency} does not contain an action"
        )));
    };
    let Some(implementation_dep) = actions.get(method) else {
        return Err(BackendError::Refused(format!(
            "Method {method} not found in dependency {dependency} actions"
        )));
    };
    let implementation = implementation_dep
        .get("implementation")
        .map(py_str)
        .unwrap_or_default();
    let target = target(ctx, parse_id(&implementation)?).await?;
    if !target.implementation.agent_available {
        return Err(nobody());
    }
    // A dependency bound to several agents is called on one of them, picked here. That is no
    // way to choose whose state a stateful action reads or changes: the binding names one.
    if target.action.stateful && several > 1 {
        return Err(BackendError::Refused(format!(
            "{STATEFUL_BINDS_ONE}: {method} of dependency {dependency} is stateful, and the dependency is bound to {several} agents. Bind it to one."
        )));
    }
    let nested = implementation_dep
        .get("dependencies")
        .cloned()
        .unwrap_or(Value::Null);
    let args = Names::of_entry(chosen).args.remove(method);
    Ok((target, nested, args.unwrap_or_default()))
}

/// `str(value)` of the Python object `json.loads` would build.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => pyjson::repr(other),
    }
}

/// The args with the declared default of every port left empty: what the call runs with, as its
/// agent reads an empty arg. An empty arg without a default stays as it was given.
fn with_defaults(args: &Map<String, Value>, ports: &Value) -> Map<String, Value> {
    let mut filled = args.clone();
    for port in ports.as_array().into_iter().flatten() {
        let (Some(key), Some(default)) = (
            port.get("key").and_then(Value::as_str),
            port.get("default").filter(|default| !default.is_null()),
        ) else {
            continue;
        };
        if filled.get(key).is_none_or(Value::is_null) {
            filled.insert(key.to_owned(), default.clone());
        }
    }
    filled
}

/// The structures an assignment acts on: `identifier:object` for each STRUCTURE arg, and each
/// item of a LIST of them; an open port (`*`) by the identifier its value names
/// (`acted_on_from_args`).
fn acted_on_from_args(args: &Map<String, Value>, action_args: &Value) -> Vec<String> {
    let mut acted_on = vec![];
    for port in action_args.as_array().into_iter().flatten() {
        let Some(key) = port.get("key").and_then(Value::as_str) else {
            continue;
        };
        let Some(value) = args.get(key) else {
            continue;
        };
        match port.get("kind").and_then(Value::as_str) {
            Some("STRUCTURE") => push_reference(&mut acted_on, port, value),
            Some("LIST") => {
                let item = port
                    .get("children")
                    .and_then(Value::as_array)
                    .and_then(|children| children.first())
                    .filter(|item| item.get("kind").and_then(Value::as_str) == Some("STRUCTURE"));
                if let (Some(item), Some(values)) = (item, value.as_array()) {
                    for value in values {
                        push_reference(&mut acted_on, item, value);
                    }
                }
            }
            _ => {}
        }
    }
    acted_on
}

fn push_reference(acted_on: &mut Vec<String>, port: &Value, value: &Value) {
    let declared = port
        .get("identifier")
        .and_then(Value::as_str)
        .filter(|i| !i.is_empty() && *i != rekuest_core::inputs::ports::OPEN_IDENTIFIER);
    match value {
        Value::Object(reference) => {
            let named = reference.get("__identifier").and_then(Value::as_str);
            if let Some(identifier) = declared.or(named) {
                acted_on.push(format!(
                    "{identifier}:{}",
                    py_str(reference.get("object").unwrap_or(&Value::Null))
                ));
            }
        }
        Value::String(object) => {
            if let Some(identifier) = declared {
                acted_on.push(format!("{identifier}:{object}"));
            }
        }
        _ => {}
    }
}

#[derive(Debug, sqlx::FromRow)]
struct DependencyRow {
    id: i64,
    key: String,
    action_demands: Value,
    state_demands: Value,
    auto_resolvable: bool,
    optional: bool,
    app_filter: Option<String>,
    version_filter: Option<String>,
    min_viable_instances: Option<i32>,
    max_viable_instances: Option<i32>,
    manual: bool,
    /// Slots each bound agent must have (`[{name, extent?, family}]`).
    slots: Option<Value>,
    locks: Option<Value>,
}

/// The full set of available agents matching one dependency, by id
/// (`_resolve_dependency_agents`): the agents its overwrite maps, or those of its app, and of its
/// version when it pins one (`*` or none is any).
async fn resolve_dependency_agents(
    ctx: &Context,
    dependency: &DependencyRow,
    caller: &CallerContext,
    overwrite: Option<&ResolvedDependencyInput>,
) -> BackendResult<Vec<i64>> {
    let by_app = || async {
        // Without an app there is nothing to resolve by: the dependency is unbound.
        if dependency
            .app_filter
            .as_deref()
            .filter(|app| !app.is_empty())
            .is_none()
        {
            // Unless its demands name their actions outright: then it is whoever implements
            // them all. A flow's steps are named so: by what they are, not by whose they are.
            let hashes = demanded_hashes(&dependency.action_demands);
            if !hashes.is_empty() {
                let agents: Vec<i64> = sqlx::query_scalar(&format!(
                    "SELECT a.id FROM facade_agent a
                      WHERE a.organization_id = $3 AND {PICKABLE}
                        AND (SELECT count(DISTINCT ac.hash) FROM facade_implementation i
                               JOIN facade_action ac ON ac.id = i.action_id
                              WHERE i.agent_id = a.id AND ac.hash = ANY($2)) = $4
                      ORDER BY a.id"
                ))
                .bind(live_cutoff(ctx))
                .bind(&hashes)
                .bind(caller.organization)
                .bind(hashes.len() as i64)
                .fetch_all(&ctx.db)
                .await?;
                if agents.is_empty() && !dependency.optional {
                    return Err(BackendError::Refused(format!(
                        "No agent that implements what dependency {} names is available right now",
                        dependency.key
                    )));
                }
                return Ok(agents);
            }
            return if dependency.optional {
                Ok(vec![])
            } else {
                Err(BackendError::Refused(format!(
                    "Dependency {} is auto resolvable but names no app to resolve it by. Please provide a dependency overwrite for this dependency to ensure it can be resolved properly.",
                    dependency.key
                )))
            };
        }
        Ok(sqlx::query_scalar::<_, i64>(&format!(
            "SELECT a.id FROM facade_agent a JOIN authentikate_app app ON app.id = a.app_id
                    JOIN authentikate_release r ON r.id = a.release_id
              WHERE app.identifier = $2 AND a.organization_id = $3 AND {PICKABLE}
                AND ($4::varchar IS NULL OR $4 IN ('', '*') OR r.version = $4)
              ORDER BY a.id"
        ))
        .bind(live_cutoff(ctx))
        .bind(&dependency.app_filter)
        .bind(caller.organization)
        .bind(&dependency.version_filter)
        .fetch_all(&ctx.db)
        .await?)
    };
    match overwrite {
        Some(overwrite) if overwrite.auto_resolve => {
            if !dependency.auto_resolvable {
                return Err(BackendError::Refused(format!(
                    "Dependency {} is not auto resolvable, but was provided with an overwrite that has auto_resolve set to true. Please either set auto_resolve to false for this dependency overwrite, or make the dependency auto resolvable in the system.",
                    dependency.key
                )));
            }
            by_app().await
        }
        Some(overwrite) => {
            let ids = overwrite
                .mapped_agents
                .iter()
                .map(|mapped| parse_id(&mapped.agent))
                .collect::<BackendResult<Vec<i64>>>()?;
            // The caller's own organization's agents: an id from elsewhere binds nothing.
            let available: Vec<i64> = sqlx::query_scalar(&format!(
                "SELECT a.id FROM facade_agent a
                  WHERE a.id = ANY($2) AND a.organization_id = $3 AND {AVAILABLE} ORDER BY a.id"
            ))
            .bind(live_cutoff(ctx))
            .bind(&ids)
            .bind(caller.organization)
            .fetch_all(&ctx.db)
            .await?;
            // A pin is a promise: whoever pinned an agent (having prepared it, or seen it in a
            // dry run) gets that agent or a refusal, never a run on whatever is left.
            let gone: Vec<String> = ids
                .iter()
                .filter(|id| !available.contains(id))
                .map(i64::to_string)
                .collect();
            if !gone.is_empty() {
                return Err(BackendError::Refused(format!(
                    "Dependency {} is pinned to agent {}, which cannot take work right now (offline, or not of your organization). Pin an available agent, or let the dependency resolve itself.",
                    dependency.key,
                    gone.join(", ")
                )));
            }
            Ok(available)
        }
        None if dependency.auto_resolvable => by_app().await,
        // An optional dependency may be left unbound: the call runs without it.
        None if dependency.optional => Ok(vec![]),
        None => Err(BackendError::Refused(format!(
            "Dependency {} does not resolve itself: choose the agent for it.",
            dependency.key
        ))),
    }
}

/// One level of a dependency tree: an implementation's dependencies, resolved.
#[derive(Debug, Clone, Default)]
struct Level {
    /// The snapshot: dependency key → the agents bound to it, each with its implementations
    /// and, below those, their own level.
    dependencies: Map<String, Value>,
    /// A dry run's notes, by dependency key: the declared dependency and why it is unmet.
    meta: Map<String, Value>,
}

/// One resolve of a dependency tree, from the assigned implementation down: what it binds is
/// frozen on the root task, and every child inherits its subtree from its parent.
struct Resolve<'a> {
    ctx: &'a Context,
    caller: &'a CallerContext,
    /// A dry run notes what cannot be met on its node and goes on; an assign refuses.
    collect: bool,
    /// The implementations from the root down to the level being resolved.
    path: Vec<i64>,
    /// How many dependencies a dry run found unmet.
    unmet: usize,
}

impl<'a> Resolve<'a> {
    fn new(ctx: &'a Context, caller: &'a CallerContext, collect: bool) -> Self {
        Self {
            ctx,
            caller,
            collect,
            path: vec![],
            unmet: 0,
        }
    }

    fn path(&self, implementation: i64) -> String {
        self.path
            .iter()
            .chain([&implementation])
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(" → ")
    }

    /// The level of `implementation`. `overwrites` are this level's alone: a pin for a level
    /// further down sits under the agent it is for, since keys repeat across levels.
    fn level<'s>(
        &'s mut self,
        implementation: i64,
        overwrites: &'s [ResolvedDependencyInput],
    ) -> Pin<Box<dyn Future<Output = BackendResult<Level>> + Send + 's>> {
        Box::pin(async move {
            // An actor runs one call at a time by default: a workflow that reaches itself
            // would wait on itself.
            if self.path.contains(&implementation) {
                return Err(BackendError::Refused(format!(
                    "Dependency cycle: implementation {implementation} depends on itself ({})",
                    self.path(implementation)
                )));
            }
            let limit = self.ctx.settings.dependency_max_depth;
            if self.path.len() > limit {
                return Err(BackendError::Refused(format!(
                    "Dependencies nest deeper than {limit} levels ({})",
                    self.path(implementation)
                )));
            }
            self.path.push(implementation);
            let level = self.dependencies_of(implementation, overwrites).await;
            self.path.pop();
            level
        })
    }

    async fn dependencies_of(
        &mut self,
        implementation: i64,
        overwrites: &[ResolvedDependencyInput],
    ) -> BackendResult<Level> {
        let dependencies: Vec<DependencyRow> = sqlx::query_as(
            "SELECT id, key, action_demands, state_demands, auto_resolvable, optional, app_filter, version_filter,
                    min_viable_instances, max_viable_instances, manual, slots, locks
               FROM facade_dependency WHERE implementation_id = $1 ORDER BY id",
        )
        .bind(implementation)
        .fetch_all(&self.ctx.db)
        .await?;
        let mut level = Level::default();
        for dependency in &dependencies {
            let overwrite = overwrites.iter().find(|o| o.key == dependency.key);
            let (entries, unmet) = match self.bind(dependency, overwrite).await {
                Ok(entries) => (entries, None),
                Err(BackendError::Refused(reason)) if self.collect => {
                    self.unmet += 1;
                    (vec![], Some(reason))
                }
                Err(e) => return Err(e),
            };
            level
                .dependencies
                .insert(dependency.key.clone(), Value::Array(entries));
            if self.collect {
                // Whether a person could do it instead ("Do it myself"), and if not, why.
                let by_hand = crate::human::manual_refusal(
                    dependency.manual,
                    &dependency.action_demands,
                    &dependency.state_demands,
                    dependency
                        .slots
                        .as_ref()
                        .or(dependency.locks.as_ref())
                        .unwrap_or(&Value::Null),
                );
                level.meta.insert(
                    dependency.key.clone(),
                    json!({
                        "dependency": dependency.id.to_string(),
                        "unmet": unmet,
                        "manual": {"possible": by_hand.is_none(), "reason": by_hand},
                    }),
                );
            }
        }
        Ok(level)
    }

    /// The agents bound to one dependency, each with what it implements of it.
    ///
    /// Agents somebody named all have to answer the dependency. Of those found for it, the ones
    /// that do not (an older version without the action, say) are passed over.
    async fn bind(
        &mut self,
        dependency: &DependencyRow,
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<Vec<Value>> {
        let agents =
            resolve_dependency_agents(self.ctx, dependency, self.caller, overwrite).await?;
        if overwrite.is_none_or(|overwrite| overwrite.auto_resolve) {
            return self.bind_found(dependency, agents, overwrite).await;
        }
        self.enough(dependency, agents.len(), 0, &[])?;
        let matched = agents.len();
        // Named for a place there is one of: none of them is dropped quietly.
        if dependency.max_viable_instances == Some(1) && matched > 1 {
            return Err(BackendError::Refused(format!(
                "Dependency {} is one agent, and {matched} were chosen: choose one.",
                dependency.key
            )));
        }
        let agents = self.capped(dependency, agents).await?;
        let (entries, stateful) = self.answers(dependency, &agents, overwrite).await?;
        one_if_stateful(dependency, stateful, matched)?;
        Ok(entries)
    }

    /// Bind those of the `found` agents that answer `dependency`.
    async fn bind_found(
        &mut self,
        dependency: &DependencyRow,
        found: Vec<i64>,
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<Vec<Value>> {
        let mut fit: Vec<(i64, Vec<Value>)> = vec![];
        // A dry run's agents that answer it, but have an unmet dependency of their own.
        let mut halfway: Vec<(i64, Vec<Value>)> = vec![];
        let mut unfit: Vec<String> = vec![];
        let mut stateful = None;
        let (before, mut below) = (self.unmet, 0);
        for agent in found {
            let answer = self.answers(dependency, &[agent], overwrite).await;
            let unmet = std::mem::replace(&mut self.unmet, before) - before;
            match answer {
                Ok((entries, acts)) => {
                    stateful = stateful.or(acts);
                    if unmet == 0 {
                        fit.push((agent, entries));
                    } else {
                        below += unmet;
                        halfway.push((agent, entries));
                    }
                }
                Err(BackendError::Refused(why)) => unfit.push(why),
                Err(e) => return Err(e),
            }
        }
        if fit.is_empty() {
            // An optional dependency nobody answers stays unbound.
            if dependency.optional {
                return Ok(vec![]);
            }
            if halfway.is_empty() && unfit.len() == 1 {
                return Err(BackendError::Refused(unfit.remove(0)));
            }
            self.unmet += below;
            fit = halfway;
        }
        // It needs somebody: what is bound now is all the run gets.
        self.enough(dependency, fit.len(), 1, &unfit)?;
        one_if_stateful(dependency, stateful, fit.len())?;
        let agents = fit.iter().map(|(agent, _)| *agent).collect();
        let kept = self.capped(dependency, agents).await?;
        Ok(fit
            .into_iter()
            .filter(|(agent, _)| kept.contains(agent))
            .flat_map(|(_, entries)| entries)
            .collect())
    }

    /// Refuse `dependency` with fewer agents than its minimum, or `else_min` if it names none.
    fn enough(
        &self,
        dependency: &DependencyRow,
        agents: usize,
        else_min: i64,
        unfit: &[String],
    ) -> BackendResult<()> {
        let min = dependency.min_viable_instances.map_or(else_min, i64::from);
        // An optional dependency nobody answers stays unbound; a bound one needs its minimum.
        if agents as i64 >= min || (dependency.optional && agents == 0) {
            return Ok(());
        }
        let app = dependency
            .app_filter
            .as_deref()
            .filter(|app| !app.is_empty())
            .map(|app| format!(" of app {app}"))
            .unwrap_or_default();
        let mut reason = format!(
            "Not enough agents found for dependency {}: it needs at least {min}{app}, and {agents} can take work right now",
            dependency.key
        );
        if !unfit.is_empty() {
            reason = format!("{reason}. Passed over: {}", unfit.join("; "));
        }
        Err(BackendError::Refused(reason))
    }

    /// At most as many `agents` as `dependency` wants, the least busy ones, by id.
    async fn capped(
        &self,
        dependency: &DependencyRow,
        agents: Vec<i64>,
    ) -> BackendResult<Vec<i64>> {
        let max = match dependency.max_viable_instances {
            Some(max) if agents.len() > max.max(0) as usize => max.max(0),
            _ => return Ok(agents),
        };
        let mut kept: Vec<i64> = sqlx::query_scalar(&format!(
            "SELECT a.id FROM facade_agent a WHERE a.id = ANY($1)
              ORDER BY {LOAD}, random() LIMIT $2"
        ))
        .bind(&agents)
        .bind(i64::from(max))
        .fetch_all(&self.ctx.db)
        .await?;
        kept.sort_unstable();
        Ok(kept)
    }

    /// What `agents` answer `dependency` with, and a stateful action among it, if there is one.
    /// Refused if one of them does not have all it demands.
    async fn answers(
        &mut self,
        dependency: &DependencyRow,
        agents: &[i64],
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<(Vec<Value>, Option<String>)> {
        for &agent in agents {
            names_declared(dependency, &names_of(overwrite, agent), agent)?;
        }
        self.states_met(dependency, agents, overwrite).await?;
        self.slots_met(dependency, agents, overwrite).await?;
        self.locks_met(dependency, agents, overwrite).await?;
        self.entries(dependency, agents, overwrite).await
    }

    /// Refuse an agent bound to `dependency` that cannot lend a lock it demands (a protocol's
    /// `Lock`).
    async fn locks_met(
        &self,
        dependency: &DependencyRow,
        agents: &[i64],
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<()> {
        let keys = dependency.locks.as_ref().and_then(Value::as_array);
        for key in keys.into_iter().flatten().filter_map(Value::as_str) {
            for &agent in agents {
                let names = names_of(overwrite, agent);
                let key = names.locks.get(key).map_or(key, String::as_str);
                if let Some(why) = crate::locks::has_no(&self.ctx.db, agent, key).await? {
                    return Err(BackendError::Refused(format!(
                        "Dependency {}: {why}",
                        dependency.key
                    )));
                }
            }
        }
        Ok(())
    }

    /// Refuse an agent bound to `dependency` without a slot it demands (a protocol's `Slot`),
    /// or with one smaller than demanded. A slot of no extent is not measured, so it passes.
    /// A slot named otherwise by the binding is looked for under its own name; such a name has
    /// to be one of the agent's slots, and no two names may mean the same one.
    async fn slots_met(
        &self,
        dependency: &DependencyRow,
        agents: &[i64],
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<()> {
        // A demanded name the binding leaves alone means the slot of that name.
        let demanded: Vec<&str> = dependency
            .slots
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|demand| demand.get("name").and_then(Value::as_str))
            .collect();
        for &agent in agents {
            let names = names_of(overwrite, agent).slots;
            let kept: Vec<String> = demanded
                .iter()
                .filter(|name| !names.contains_key(**name))
                .map(|name| name.to_string())
                .collect();
            let mut meant: Vec<&String> = names.values().chain(kept.iter()).collect();
            meant.sort();
            if let Some(twice) = meant.windows(2).find(|pair| pair[0] == pair[1]) {
                return Err(BackendError::Refused(format!(
                    "Dependency {}: two slot names mean slot {:?} of agent {agent}",
                    dependency.key, twice[0]
                )));
            }
            for (name, slot) in &names {
                let pattern = format!("{}[%", slot.replace('%', "\\%").replace('_', "\\_"));
                let there: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM facade_slot
                                     WHERE agent_id = $1 AND (name = $2 OR name LIKE $3))",
                )
                .bind(agent)
                .bind(slot)
                .bind(&pattern)
                .fetch_one(&self.ctx.db)
                .await?;
                if !there {
                    return Err(BackendError::Refused(format!(
                        "Dependency {}: {name:?} is to mean slot {slot:?} of agent {agent}, which it has not",
                        dependency.key
                    )));
                }
            }
        }
        for demand in dependency
            .slots
            .as_ref()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = demand
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let family = demand
                .get("family")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let takes = crate::fit::box3(demand.get("extent"));
            for agent in agents {
                let name = crate::place_requires::renamed(&names_of(overwrite, *agent).slots, name);
                let name = name.as_str();
                let pattern = format!("{}[%", name.replace('%', "\\%").replace('_', "\\_"));
                let slots: Vec<(Option<Value>, Option<f64>)> = sqlx::query_as(
                    "SELECT extent, seat_tolerance FROM facade_slot
                      WHERE agent_id = $1 AND (CASE WHEN $3 THEN name LIKE $4 ELSE name = $2 END)",
                )
                .bind(agent)
                .bind(name)
                .bind(family)
                .bind(&pattern)
                .fetch_all(&self.ctx.db)
                .await?;
                if slots.is_empty() {
                    let what = if family { "slot family" } else { "slot" };
                    return Err(BackendError::Refused(format!(
                        "Dependency {}: agent {agent} has no {what} {name:?}",
                        dependency.key
                    )));
                }
                let Some(takes) = takes else {
                    continue;
                };
                let misfit = slots.iter().find_map(|(extent, tolerance)| {
                    crate::fit::misfit(takes, crate::fit::box3(extent.as_ref()), *tolerance)
                });
                if let Some(misfit) = misfit {
                    return Err(BackendError::Refused(format!(
                        "Dependency {}: slot {name:?} of agent {agent} does not take {takes:?} m ({misfit})",
                        dependency.key
                    )));
                }
            }
        }
        Ok(())
    }

    /// Refuse an agent bound to `dependency` that lacks a state it demands, or has it with
    /// other fields: the call would read a state that is not there.
    async fn states_met(
        &self,
        dependency: &DependencyRow,
        agents: &[i64],
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<()> {
        for slot in dependency.state_demands.as_array().into_iter().flatten() {
            let demand: StateDemandInputModel = slot
                .get("demand")
                .filter(|demand| !demand.is_null())
                .and_then(|demand| serde_json::from_value(demand.clone()).ok())
                .unwrap_or_default();
            let optional = slot
                .get("optional")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let name = slot.get("key").and_then(Value::as_str).unwrap_or_default();
            let pinned = demand
                .key
                .as_deref()
                .filter(|key| !key.is_empty())
                .unwrap_or(name);
            for &agent in agents {
                // A binding may name the agent's state the implementation reads by `name`.
                let names = names_of(overwrite, agent);
                let key = names.states.get(name).map_or(pinned, String::as_str);
                // The state by its key, else by its interface: as a guard finds it.
                let fields: Option<Option<Value>> = sqlx::query_scalar(
                    "SELECT d.ports FROM facade_state s
                       JOIN facade_statedefinition d ON d.id = s.definition_id
                      WHERE s.agent_id = $1 AND (s.key = $2 OR s.interface = $2)
                      ORDER BY (s.key = $2) DESC, s.id LIMIT 1",
                )
                .bind(agent)
                .bind(key)
                .fetch_optional(&self.ctx.db)
                .await?;
                let Some(fields) = fields else {
                    if optional {
                        continue;
                    }
                    return Err(BackendError::Refused(format!(
                        "Dependency {}: agent {agent} has no state {key}",
                        dependency.key
                    )));
                };
                if let Some(reason) =
                    unmet_state_demand(&demand, fields.as_ref().unwrap_or(&Value::Null))
                {
                    return Err(BackendError::Refused(format!(
                        "Dependency {}: the state {key} of agent {agent} is not what is demanded: {reason}",
                        dependency.key
                    )));
                }
            }
        }
        Ok(())
    }

    /// The per-agent implementation maps of one dependency (`_build_dependency_entries`): each
    /// action demand's slot mapped to the agent's implementation of the demanded action, and
    /// that implementation's own level below it. State demands select agents; they have no
    /// per-call representation. With it, a stateful action among them (see [`one_if_stateful`]).
    async fn entries(
        &mut self,
        dependency: &DependencyRow,
        agents: &[i64],
        overwrite: Option<&ResolvedDependencyInput>,
    ) -> BackendResult<(Vec<Value>, Option<String>)> {
        // Slot → action key: the demand's key names the action; the slot key stands in for it
        // when the demand pins none. A later slot for the same action wins, as in the dict.
        // A demand by hash names its action outright: there the hash is what is looked up.
        let mut action_keys: Vec<(String, String)> = vec![];
        let hashed = demanded_hashes(&dependency.action_demands);
        // What each slot demands of the action bound to it: (action key, slot, demand).
        let mut demanded: Vec<(String, String, ActionDemandInputModel)> = vec![];
        for demand in dependency.action_demands.as_array().into_iter().flatten() {
            let slot = demand
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let named = |field: &str| {
                demand
                    .get("demand")
                    .and_then(|d| d.get(field))
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                    .map(str::to_owned)
            };
            let action_key = named("hash")
                .or_else(|| named("key"))
                .unwrap_or_else(|| slot.clone());
            if let Some(model) = demand
                .get("demand")
                .filter(|demand| !demand.is_null())
                .and_then(|demand| serde_json::from_value(demand.clone()).ok())
            {
                demanded.push((action_key.clone(), slot.clone(), model));
            }
            match action_keys.iter_mut().find(|(key, _)| *key == action_key) {
                Some(entry) => entry.1 = slot,
                None => action_keys.push((action_key, slot)),
            }
        }

        // (agent, action key, action hash, implementation, has dependencies of its own, is a
        //  wrapper, the action's name, args and returns, whether it is stateful)
        #[allow(clippy::type_complexity)]
        let mut found: Vec<(
            i64,
            String,
            String,
            i64,
            bool,
            bool,
            String,
            Option<Value>,
            Option<Value>,
            bool,
        )> = vec![];
        if !agents.is_empty() && !action_keys.is_empty() {
            // With the actions a binding names for its agents' methods.
            let renamed: Vec<String> = agents
                .iter()
                .flat_map(|&agent| names_of(overwrite, agent).actions.into_values())
                .collect();
            let keys: Vec<&str> = action_keys
                .iter()
                .map(|(key, _)| key.as_str())
                .chain(renamed.iter().map(String::as_str))
                .collect();
            found = sqlx::query_as(
                "SELECT i.agent_id, ac.key, ac.hash, i.id,
                        EXISTS (SELECT 1 FROM facade_dependency d WHERE d.implementation_id = i.id),
                        i.higher_order_for_id IS NOT NULL, ac.name, ac.args, ac.returns, ac.stateful
                   FROM facade_implementation i JOIN facade_action ac ON ac.id = i.action_id
                  WHERE i.agent_id = ANY($1) AND (ac.key = ANY($2) OR ac.hash = ANY($3))
                  ORDER BY i.id",
            )
            .bind(agents)
            .bind(&keys)
            .bind(&hashed)
            .fetch_all(&self.ctx.db)
            .await?;
        }

        let mut entries = vec![];
        let mut acts = None;
        for agent in agents {
            // What the caller pinned below this agent: one level down, for whatever is bound
            // on it that declares the key.
            let pins: &[ResolvedDependencyInput] = overwrite
                .filter(|overwrite| !overwrite.auto_resolve)
                .and_then(|overwrite| {
                    overwrite
                        .mapped_agents
                        .iter()
                        .find(|mapped| mapped.agent.trim() == agent.to_string())
                })
                .map(|mapped| mapped.dependencies.as_slice())
                .unwrap_or_default();
            let mut actions = Map::new();
            let names = names_of(overwrite, *agent);
            for (action_key, slot) in &action_keys {
                // A method the binding names an action for is that action, by its key.
                let renamed = names.actions.get(slot);
                let (looked_for, by_hash) = match renamed {
                    Some(key) => (key, false),
                    None => (action_key, hashed.contains(action_key)),
                };
                let Some((_, _, _, implementation, nested, wrapper, name, args, returns, stateful)) =
                    found.iter().rev().find(|(a, key, hash, ..)| {
                        a == agent && (if by_hash { hash } else { key }) == looked_for
                    })
                else {
                    return Err(BackendError::Refused(format!(
                        "No implementation found for dependency demand {slot} on agent {agent}"
                    )));
                };
                if *stateful && acts.is_none() {
                    acts = Some(format!("{slot} of dependency {} is {name}", dependency.key));
                }
                // The action is there by its key; it also has to take and return what is
                // demanded, or the call made through this binding fails inside the agent.
                // Renamed, what this method demands is what is checked.
                let applies = |(key, demanding, _): &&(String, String, ActionDemandInputModel)| {
                    key == action_key && (renamed.is_none() || demanding == slot)
                };
                for (_, demanding, demand) in demanded.iter().filter(applies) {
                    let unmet = |demand: &ActionDemandInputModel| {
                        unmet_action_demand(
                            demand,
                            name,
                            args.as_ref().unwrap_or(&Value::Null),
                            returns.as_ref().unwrap_or(&Value::Null),
                        )
                    };
                    let reason = match names.args.get(demanding) {
                        Some(names) => {
                            with_arg_names(demand, names).map_or_else(Some, |demand| unmet(&demand))
                        }
                        None => unmet(demand),
                    };
                    if let Some(reason) = reason {
                        return Err(BackendError::Refused(format!(
                            "Dependency {}: {action_key} on agent {agent} is not what {demanding} demands: {reason}",
                            dependency.key
                        )));
                    }
                }
                let mut bound =
                    json!({"implementation": implementation.to_string(), "dependencies": {}});
                if *nested {
                    // A wrapper resolves its own dependencies when it is assigned, not from
                    // its parent's snapshot.
                    if *wrapper {
                        return Err(BackendError::Refused(format!(
                            "Dependency {}: {slot} on agent {agent} is a higher-order implementation with dependencies of its own, which cannot be nested yet",
                            dependency.key
                        )));
                    }
                    let below = self.level(*implementation, pins).await?;
                    bound["dependencies"] = Value::Object(below.dependencies);
                    if self.collect {
                        bound["meta"] = Value::Object(below.meta);
                    }
                }
                actions.insert(slot.clone(), bound);
            }
            let mut entry = json!({"agent": agent.to_string(), "actions": actions});
            let names = names_of(overwrite, *agent);
            if !names.is_empty() {
                entry["names"] = json!(names);
            }
            entries.push(entry);
        }
        Ok((entries, acts))
    }
}

/// A call through a binding goes to one of its agents, picked per call. That is no way to choose
/// whose state a stateful action reads or changes, so the run is refused here, before it starts,
/// and not at the call in its middle. `matched` is before the cap: a cap of one does not say
/// which one.
fn one_if_stateful(
    dependency: &DependencyRow,
    stateful: Option<String>,
    matched: usize,
) -> BackendResult<()> {
    match stateful {
        Some(what) if matched > 1 => Err(BackendError::Refused(format!(
            "{STATEFUL_BINDS_ONE}: {what}, which is stateful, and {matched} agents answer the dependency {}. Bind it to one.",
            dependency.key
        ))),
        _ => Ok(()),
    }
}

/// The dependency snapshot frozen onto a task (`build_dependency_dict`): the whole tree below
/// `implementation`.
pub(crate) async fn build_dependency_dict(
    ctx: &Context,
    implementation: i64,
    caller: &CallerContext,
    overwrites: &[ResolvedDependencyInput],
) -> BackendResult<Map<String, Value>> {
    let level = Resolve::new(ctx, caller, false)
        .level(implementation, overwrites)
        .await?;
    Ok(level.dependencies)
}

/// What assigning `implementation` with these overwrites would bind, without assigning: the
/// tree as a task would freeze it (`dependencies`), the declared dependency and the reason it
/// is unmet for every node (`meta`, and `meta` beside each nested `dependencies`), and
/// whether an assign would go through (`satisfied`).
pub async fn resolve_dependencies(
    ctx: &Context,
    principal: &CallerContext,
    implementation: &str,
    overwrites: &[ResolvedDependencyInput],
) -> BackendResult<Value> {
    let implementation = parse_id(implementation)?;
    let organization: i64 = get(
        sqlx::query_scalar(
            "SELECT a.organization_id FROM facade_implementation i
               JOIN facade_agent a ON a.id = i.agent_id WHERE i.id = $1",
        )
        .bind(implementation)
        .fetch_optional(&ctx.db)
        .await?,
        "Implementation",
    )?;
    if principal.organization != Some(organization) {
        return Err(BackendError::Forbidden(format!(
            "Implementation {implementation} is not in your organization."
        )));
    }
    let mut resolve = Resolve::new(ctx, principal, true);
    let level = resolve.level(implementation, overwrites).await?;
    let dependencies = Value::Object(level.dependencies);
    let agent: i64 = sqlx::query_scalar("SELECT agent_id FROM facade_implementation WHERE id = $1")
        .bind(implementation)
        .fetch_one(&ctx.db)
        .await?;
    let routes = crate::routes::forecast(&ctx.db, implementation, agent, &dependencies).await?;
    let taught = !routes.iter().any(|route| route["missing"] == true);
    Ok(json!({
        "dependencies": dependencies,
        "meta": level.meta,
        "satisfied": resolve.unmet == 0 && taught,
        "routes": routes,
    }))
}

/// `(client, user, organization)` → the id of its `Caller`. The row never changes and nobody but a
/// cascade (its user, client or organization deleted) removes it, so it is looked up once; an
/// assign that finds it gone forgets it ([`forget_caller`]).
type Callers = Mutex<HashMap<(i64, i64, i64), i64>>;

fn callers() -> &'static Callers {
    static CALLERS: OnceLock<Callers> = OnceLock::new();
    CALLERS.get_or_init(Callers::default)
}

/// How many callers are remembered before all are forgotten.
const CALLERS_MAX: usize = 4096;

fn forget_caller(caller: i64) {
    let mut callers = callers().lock().expect("callers lock");
    callers.retain(|_, id| *id != caller);
}

/// The durable `Caller` of an identity (`get_caller_for_context`).
pub async fn get_caller_for_context(
    executor: impl sqlx::PgExecutor<'_>,
    caller: &CallerContext,
) -> BackendResult<i64> {
    let Some(organization) = caller.organization else {
        return Err(BackendError::Refused(
            "Cannot assign without an organization".into(),
        ));
    };
    let identity = (caller.client, caller.user, organization);
    let known = callers()
        .lock()
        .expect("callers lock")
        .get(&identity)
        .copied();
    if let Some(id) = known {
        return Ok(id);
    }
    let id = sqlx::query_scalar(
        "INSERT INTO facade_caller (client_id, user_id, organization_id) VALUES ($1, $2, $3)
         ON CONFLICT (client_id, user_id, organization_id) DO UPDATE SET client_id = EXCLUDED.client_id
         RETURNING id",
    )
    .bind(caller.client)
    .bind(caller.user)
    .bind(organization)
    .fetch_one(executor)
    .await?;
    let mut callers = callers().lock().expect("callers lock");
    if callers.len() >= CALLERS_MAX {
        callers.clear();
    }
    callers.insert(identity, id);
    Ok(id)
}

// ---------------------------------------------------------------------------------------------
// assign
// ---------------------------------------------------------------------------------------------

#[derive(Debug, sqlx::FromRow)]
struct ExistingRow {
    id: i64,
    reference: String,
    call_key: Option<String>,
    action_id: i64,
    implementation_id: Option<i64>,
    action_hash: String,
    dependency: Option<String>,
    dependency_method: Option<String>,
    args_hash: Option<String>,
    agent_id: i64,
    interface: Option<String>,
    /// Found by `(caller, reference)` alone, not by its place in a parent's run.
    by_reference: bool,
}

/// The task an earlier delivery of this very assign created (`_existing_assign`): by
/// `(parent, call_key)`, then `(parent, parent_step)`, then `(caller, reference)`.
async fn existing_assign(
    db: &PgPool,
    caller: i64,
    input: &AssignInput,
    reference: Option<&str>,
) -> BackendResult<Option<ExistingRow>> {
    let parent = input.parent.as_deref().map(parse_id).transpose()?;
    let placed = parent.is_some() && (input.call_key.is_some() || input.parent_step.is_some());
    if !placed && reference.is_none() {
        return Ok(None); // nothing it could be found by
    }
    Ok(sqlx::query_as(
        "SELECT t.id, t.reference, t.call_key, t.action_id, t.implementation_id,
                a.hash AS action_hash, t.dependency, t.dependency_method, t.args_hash, t.agent_id,
                i.interface, found.rank = 2 AS by_reference
           FROM (
             (SELECT id, 0 AS rank FROM facade_task
               WHERE parent_id = $1 AND call_key = $2 ORDER BY id LIMIT 1)
             UNION ALL
             (SELECT id, 1 FROM facade_task
               WHERE parent_id = $1 AND parent_step = $3 ORDER BY id LIMIT 1)
             UNION ALL
             (SELECT id, 2 FROM facade_task
               WHERE caller_id = $4 AND reference = $5 ORDER BY id LIMIT 1)
           ) found
           JOIN facade_task t ON t.id = found.id
           JOIN facade_action a ON a.id = t.action_id
           LEFT JOIN facade_implementation i ON i.id = t.implementation_id
          ORDER BY found.rank LIMIT 1",
    )
    .bind(parent)
    .bind(&input.call_key)
    .bind(input.parent_step)
    .bind(caller)
    .bind(reference)
    .fetch_optional(db)
    .await?)
}

/// A reference found again is the same assign only if it asks for the same thing: the same
/// action (as far as the request names it) with the same arguments. A reference reused for
/// anything else is refused, never answered with the earlier task: the caller would take
/// another call's result for its own.
fn check_the_reference_names_the_same_assign(
    existing: &ExistingRow,
    input: &AssignInput,
) -> BackendResult<()> {
    if !existing.by_reference {
        return Ok(());
    }
    fn named(given: &Option<String>) -> Option<&str> {
        given.as_deref().filter(|g| !g.is_empty())
    }
    let implementation = existing.implementation_id.map(|id| id.to_string());
    let another_target = named(&input.action).is_some_and(|a| existing.action_id.to_string() != a)
        || named(&input.action_hash).is_some_and(|h| existing.action_hash != h)
        || named(&input.implementation).is_some_and(|i| implementation.as_deref() != Some(i))
        || named(&input.agent).is_some_and(|a| existing.agent_id.to_string() != a)
        || named(&input.interface).is_some_and(|i| existing.interface.as_deref() != Some(i))
        || (named(&input.dependency).is_some()
            && (
                existing.dependency.as_deref(),
                existing.dependency_method.as_deref(),
            ) != (input.dependency.as_deref(), input.method.as_deref()));
    let other_args = existing
        .args_hash
        .as_deref()
        .is_some_and(|hash| hash != args_hash(&input.args));
    if another_target || other_args {
        return Err(BackendError::Refused(format!(
            "Reference {} already names task {}, which was assigned {}. A reference names one assignment: use a new one for a new call.",
            pyjson::repr_str(&existing.reference),
            existing.id,
            if another_target {
                "to something else"
            } else {
                "with other arguments"
            }
        )));
    }
    Ok(())
}

/// A call key found again must name the call it named before (`_check_it_is_the_same_call`):
/// a resumed workflow that names something else took another path.
fn check_it_is_the_same_call(existing: &ExistingRow, input: &AssignInput) -> BackendResult<()> {
    let Some(call_key) = input.call_key.as_deref() else {
        return Ok(());
    };
    if existing.call_key.as_deref() != Some(call_key) {
        return Ok(());
    }
    let differs = input
        .action
        .as_deref()
        .is_some_and(|a| existing.action_id.to_string() != a)
        || input.implementation.as_deref().is_some_and(|i| {
            existing
                .implementation_id
                .map_or("None".to_owned(), |id| id.to_string())
                != i
        })
        || input
            .action_hash
            .as_deref()
            .is_some_and(|h| existing.action_hash != h)
        || (input.dependency.is_some()
            && (
                existing.dependency.as_deref(),
                existing.dependency_method.as_deref(),
            ) != (input.dependency.as_deref(), input.method.as_deref()));
    if differs {
        return Err(BackendError::Refused(format!(
            "Nondeterministic workflow: call {} of task {} was made to action {} before, and names something else now.",
            pyjson::repr_str(call_key),
            input.parent.as_deref().unwrap_or("None"),
            existing.action_id
        )));
    }
    Ok(())
}

/// Every column of a new `Task` row: Django fills its defaults, SQL has to name them.
#[derive(Debug, Clone)]
struct NewTask {
    action: i64,
    args: Map<String, Value>,
    /// Of the args as they were called with, where those differ (a carry's, a default filled in).
    args_hash: Option<String>,
    reference: String,
    parent: Option<i64>,
    parent_step: Option<i64>,
    call_key: Option<String>,
    root: Option<i64>,
    agent: i64,
    acted_on: Vec<String>,
    capture: bool,
    step: bool,
    implementation: i64,
    code_hash: Option<String>,
    dependency: Option<String>,
    dependency_method: Option<String>,
    resolution: Option<i64>,
    is_higher_order_child: bool,
    dependencies: Value,
    caller: i64,
    dispatched_at: Option<DateTime<Utc>>,
    dispatch_attempts: i16,
    not_before: Option<DateTime<Utc>>,
    schedule: Option<i64>,
    ephemeral: bool,
    signal: Option<i64>,
    trigger: Option<i64>,
    trigger_depth: i16,
    policy: &'static str,
    /// What the caller asked for should the agent be lost; None is the implementation's default.
    on_lost: Option<&'static str>,
    /// How often the caller lets it be sent again; None is the server's limit.
    max_resumes: Option<i32>,
    /// Created `HELD`: an agent's child waiting for a person, never dispatched until approved.
    held: bool,
    /// What the agent's state must hold for it to run; stored NULL when there is none.
    state_requires: Vec<StateRequirement>,
    /// The space a root run was started in (the assign's `space`).
    space: Option<i64>,
    /// Where in a trace the task was assigned (see [`crate::trace`]).
    traceparent: Option<String>,
    /// How long it is expected to take, in seconds, and whether a person said so.
    duration_seconds: Option<i32>,
    duration_explicit: bool,
    /// How long before `not_before` it reminds; None is the default lead.
    remind_before_seconds: Option<i32>,
}

impl NewTask {
    /// A task with every optional column at its model default.
    fn new(action: i64, implementation: i64, agent: i64, caller: i64, reference: String) -> Self {
        Self {
            action,
            args: Map::new(),
            args_hash: None,
            reference,
            parent: None,
            parent_step: None,
            call_key: None,
            root: None,
            agent,
            acted_on: vec![],
            capture: false,
            step: false,
            implementation,
            code_hash: None,
            dependency: None,
            dependency_method: None,
            resolution: None,
            is_higher_order_child: false,
            dependencies: Value::Null,
            caller,
            dispatched_at: None,
            dispatch_attempts: 0,
            not_before: None,
            schedule: None,
            ephemeral: false,
            signal: None,
            trigger: None,
            trigger_depth: 0,
            policy: holds::ASK,
            on_lost: None,
            max_resumes: None,
            held: false,
            state_requires: vec![],
            space: None,
            traceparent: None,
            duration_seconds: None,
            duration_explicit: false,
            remind_before_seconds: None,
        }
    }

    async fn insert(&self, conn: &mut PgConnection) -> Result<signals::TaskRow, sqlx::Error> {
        let returned: (i64, DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
            "INSERT INTO facade_task
                (action_id, args, args_hash, reference, parent_id, parent_step, call_key, root_id,
                 agent_id, acted_on, capture, step, implementation_id, code_hash, dependency,
                 dependency_method, resolution_id, is_higher_order_child, latest_event_kind,
                 latest_instruct_kind, dependencies, caller_id, dispatched_at, dispatch_attempts,
                 not_before, schedule_id, ephemeral, signal_id, trigger_id, trigger_depth, revision,
                 policy, state_requires, space_id, on_lost, max_resumes, traceparent,
                 duration_seconds, duration_explicit, remind_before_seconds)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
                     $18, CASE WHEN $30 THEN 'HELD' ELSE 'QUEUED' END, 'ASSIGN', $19, $20, $21,
                     $22, $23, $24, $25, $26, $27, $28, 1, $29, $31, $32, $33, $34, $35, $36, $37, $38)
             RETURNING id, created_at, updated_at",
        )
        .bind(self.action)
        .bind(sqlx::types::Json(Value::Object(self.args.clone())))
        .bind(
            self.args_hash
                .clone()
                .unwrap_or_else(|| args_hash(&self.args)),
        )
        .bind(&self.reference)
        .bind(self.parent)
        .bind(self.parent_step)
        .bind(&self.call_key)
        .bind(self.root)
        .bind(self.agent)
        .bind(&self.acted_on)
        .bind(self.capture)
        .bind(self.step)
        .bind(self.implementation)
        .bind(&self.code_hash)
        .bind(&self.dependency)
        .bind(&self.dependency_method)
        .bind(self.resolution)
        .bind(self.is_higher_order_child)
        .bind(sqlx::types::Json(&self.dependencies))
        .bind(self.caller)
        .bind(self.dispatched_at)
        .bind(self.dispatch_attempts)
        .bind(self.not_before)
        .bind(self.schedule)
        .bind(self.ephemeral)
        .bind(self.signal)
        .bind(self.trigger)
        .bind(self.trigger_depth)
        .bind(self.policy)
        .bind(self.held)
        .bind((!self.state_requires.is_empty()).then_some(sqlx::types::Json(&self.state_requires)))
        .bind(self.space)
        .bind(self.on_lost)
        .bind(self.max_resumes)
        .bind(&self.traceparent)
        .bind(self.duration_seconds)
        .bind(self.duration_explicit)
        .bind(self.remind_before_seconds)
        .fetch_one(conn)
        .await?;
        let (id, created_at, updated_at) = returned;
        Ok(signals::TaskRow {
            id,
            reference: self.reference.clone(),
            is_done: false,
            latest_event_kind: if self.held { "HELD" } else { "QUEUED" }.into(),
            latest_instruct_kind: "ASSIGN".into(),
            action_id: self.action,
            implementation_id: Some(self.implementation),
            agent_id: self.agent,
            root_id: self.root,
            parent_id: self.parent,
            caller_id: Some(self.caller),
            created_at,
            updated_at,
            finished_at: None,
            revision: 1,
        })
    }
}

/// When a task's duration is not given: an hour.
pub(crate) const DEFAULT_DURATION_SECONDS: i32 = 3600;

/// `implementation`'s `estimated_runtime` for these args, in seconds: its formula over the
/// descriptors of the object it reads and its agent's hardware. None without one, or when it
/// cannot be computed (the object was never described).
pub(crate) async fn estimated_seconds(
    db: &PgPool,
    implementation: i64,
    organization: i64,
    args: &Map<String, Value>,
) -> BackendResult<Option<i32>> {
    let seconds: Option<Option<f64>> = sqlx::query_scalar(
        "SELECT jsonb_path_query_first(
                    COALESCE(d.descriptors, '{}'::jsonb), i.estimated_runtime_path::jsonpath,
                    jsonb_build_object('agent', COALESCE(a.hardware, '{}'::jsonb)), true)::float8
           FROM facade_implementation i JOIN facade_agent a ON a.id = i.agent_id
           LEFT JOIN facade_argport p ON p.action_id = i.action_id AND p.parent_id IS NULL
                                     AND p.key = i.estimated_runtime_port
           LEFT JOIN facade_objectdescriptors d
                  ON d.organization_id = $2 AND d.identifier = p.identifier
                 AND d.object = COALESCE($3::jsonb -> i.estimated_runtime_port ->> 'object',
                                         $3::jsonb ->> i.estimated_runtime_port)
          WHERE i.id = $1 AND i.estimated_runtime_path IS NOT NULL",
    )
    .bind(implementation)
    .bind(organization)
    .bind(Value::Object(args.clone()))
    .fetch_optional(db)
    .await?;
    Ok(seconds
        .flatten()
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| s.ceil().min(i32::MAX as f64) as i32))
}

/// A task's duration: the one given, else the estimate, else an hour. `(seconds, explicit)`.
pub(crate) async fn task_duration(
    db: &PgPool,
    given: Option<i64>,
    implementation: i64,
    organization: i64,
    args: &Map<String, Value>,
) -> BackendResult<(i32, bool)> {
    if let Some(given) = given {
        if given < 1 || given > i32::MAX as i64 {
            return Err(BackendError::Refused(
                "duration_seconds must be a positive number of seconds.".into(),
            ));
        }
        return Ok((given as i32, true));
    }
    let estimate = estimated_seconds(db, implementation, organization, args).await?;
    Ok((estimate.unwrap_or(DEFAULT_DURATION_SECONDS), false))
}

/// Refuse scheduling work on another person's human agent without the coordinator role: a
/// person plans for themselves, a coordinator for others. Asking for something now stays open.
pub(crate) async fn check_plans_for_others(
    db: &PgPool,
    principal: &CallerContext,
    agent: i64,
) -> BackendResult<()> {
    let (kind, user): (String, i64) = get(
        sqlx::query_as("SELECT kind, user_id FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_optional(db)
            .await?,
        "Agent",
    )?;
    if kind == "HUMAN" && user != principal.user && !coordinates(principal) {
        return Err(BackendError::Forbidden(format!(
            "Scheduling work for another person needs the {COORDINATOR_ROLE} role."
        )));
    }
    Ok(())
}

/// A lost task ends LOST, and that is all.
pub const ON_LOST_FAIL: &str = "FAIL";
/// A lost workflow is sent again with what it recorded, and goes on from there.
pub const ON_LOST_RESUME: &str = "RESUME";
/// A lost task is run again from the start.
pub const ON_LOST_RESTART: &str = "RESTART";

/// What an assign asks for should its task's agent be lost while it runs (`on_lost`), checked
/// against how the implementation runs.
///
/// Nothing asked is the implementation's default: a workflow goes on from what it recorded
/// (nothing is done twice: what it did is read back, not repeated), anything else ends LOST.
/// A caller that wants no part of that says `FAIL`. Running again from the start is never a
/// default: whoever calls asks for it (`RESTART`), and theirs is the judgement that a repeat is
/// fine. What the action or its implementation says of that (`effects`) is advice to them.
pub(crate) async fn lost_policy(
    ctx: &Context,
    asked: Option<&str>,
    implementation: i64,
) -> BackendResult<Option<&'static str>> {
    let workflow = async || -> BackendResult<bool> {
        Ok(sqlx::query_scalar(
            "SELECT execution = 'WORKFLOW' FROM facade_implementation WHERE id = $1",
        )
        .bind(implementation)
        .fetch_one(&ctx.db)
        .await?)
    };
    match asked {
        None => Ok(None),
        Some(ON_LOST_FAIL) => Ok(Some(ON_LOST_FAIL)),
        Some(ON_LOST_RESUME) if workflow().await? => Ok(Some(ON_LOST_RESUME)),
        Some(ON_LOST_RESUME) => Err(BackendError::Refused(
            "on_lost RESUME needs a workflow: only what recorded its steps can go on from them. \
             Any other action can be asked to RESTART."
                .into(),
        )),
        Some(ON_LOST_RESTART) if workflow().await? => Err(BackendError::Refused(
            "on_lost RESTART is not for a workflow: what it did is recorded, and it goes on from \
             there (RESUME)."
                .into(),
        )),
        Some(ON_LOST_RESTART) => Ok(Some(ON_LOST_RESTART)),
        Some(other) => Err(BackendError::Refused(format!(
            "on_lost is FAIL, RESUME or RESTART, not {other:?}."
        ))),
    }
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(db) if db.is_unique_violation())
}

/// Commit an assign's transaction. Foreign keys are checked here: a remembered caller that is
/// gone is forgotten, so the next assign looks it up.
async fn commit(tx: sqlx::Transaction<'_, sqlx::Postgres>, caller: i64) -> BackendResult<()> {
    let committed = tx.commit().await;
    if matches!(&committed, Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation()) {
        forget_caller(caller);
    }
    Ok(committed?)
}

/// The tasks of an assign are committed: wake the agent, and tell whoever watches meanwhile.
///
/// The agent does not wait for the watchers. The wake is one redis command and the broadcasts
/// set out with it, well before an agent woken by it can have read its command and reported.
/// What is sent rather than kept (a hook's, a thing's) may be answered within the call, so there
/// the watchers hear of the task first.
async fn tell(
    ctx: &Context,
    handover: Option<(i64, i64, transport::Handover)>,
    watchers: impl Future<Output = ()>,
) {
    match handover {
        Some((_, agent, transport::Handover::Kept)) => {
            tokio::join!(crate::consumers::agent_queue::wake(ctx, agent), watchers);
        }
        Some((task, agent, handover)) => {
            watchers.await;
            handed_over(ctx, task, agent, handover).await;
        }
        None => watchers.await,
    }
}

/// The transaction that handed an `ASSIGN` over ([`transport::hand_over`]) is committed: wake
/// the agent's connection, or send it to an agent that has none.
pub(crate) async fn handed_over(
    ctx: &Context,
    task: i64,
    agent: i64,
    handover: transport::Handover,
) {
    match handover {
        transport::Handover::Kept => crate::consumers::agent_queue::wake(ctx, agent).await,
        transport::Handover::ToSend(assign) => dispatch(ctx, task, agent, *assign).await,
    }
}

/// Hand a committed task's `ASSIGN` to its agent (`_dispatch`). Never fails, and never tries
/// again: one that could not be handed over ends its task LOST, there and then, and whoever
/// assigned it decides what to do. A hook is sent its own without anyone waiting for it, and one
/// that refuses it is asked again by the pickup watchdog ([`transport::assign_to_hook`]).
pub(crate) async fn dispatch(ctx: &Context, task: i64, agent: i64, assign: Assign) {
    let handed: Result<(), transport::DeliveryError> = async {
        let kind: String = sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1")
            .bind(agent)
            .fetch_one(&ctx.db)
            .await?;
        if kind == transport::WEBHOOK {
            transport::assign_to_hook(ctx, task, agent, assign).await?;
        } else {
            let assign = ToAgent::Assign(Box::new(assign));
            transport::deliver_to_agent(ctx, agent, assign, false).await?;
        }
        Ok(())
    }
    .await;
    let Err(e) = handed else { return };
    tracing::error!(
        task,
        agent,
        "task {task} could not be handed to agent {agent}: {e}"
    );
    if let Err(e) = crate::persist::transitions::finalize_lost(
        ctx,
        task,
        "It could not be handed to its agent.",
        false,
        None,
        false,
    )
    .await
    {
        tracing::error!(task, "ending an undeliverable task failed: {e}");
    }
}

/// The space a root assign names (`space`), in the caller's organization; refused as missing
/// otherwise. A child's is ignored: the run's space is its root's.
async fn hinted_space(
    ctx: &Context,
    organization: i64,
    input: &AssignInput,
    parent: Option<i64>,
) -> BackendResult<Option<i64>> {
    let Some(space) = input.space.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if parent.is_some() {
        return Ok(None);
    }
    let found: Option<i64> =
        sqlx::query_scalar("SELECT id FROM facade_space WHERE id = $1 AND organization_id = $2")
            .bind(parse_id(space)?)
            .bind(organization)
            .fetch_optional(&ctx.db)
            .await?;
    found
        .map(Some)
        .ok_or_else(|| BackendError::Forbidden(format!("No Space {space} in this organization.")))
}

/// Create (or find) the task of an assign (`assign_with_status`). `created` is false for a resend.
///
/// Idempotency is a database guarantee: the lookup up front is a fast path, and of two
/// concurrent retries the unique constraints let one insert through; the loser returns the
/// winner's task without dispatching it and without running its hooks.
pub async fn assign_with_status(
    ctx: &Context,
    principal: &CallerContext,
    input: &AssignInput,
    origin: AssignOrigin,
) -> BackendResult<Assigned> {
    // Where in a trace the assign is made: where its caller says, else where its parent was
    // assigned. An assign is a span of its own, which the task then continues from.
    let started = Instant::now();
    let parent = match input.parent.as_deref() {
        Some(parent) => parent_row(&ctx.db, parse_id(parent)?).await?,
        None => None,
    };
    let given = crate::trace::valid(input.traceparent.as_deref())
        .or(parent.as_ref().and_then(|p| p.traceparent.as_deref()))
        .map(str::to_owned);
    let span = tracing::info_span!("assign", task = tracing::field::Empty);
    crate::trace::continue_in(&span, given.as_deref());
    let traceparent = span.in_scope(|| crate::trace::here(given.as_deref()));
    assign_traced(ctx, principal, input, origin, parent, traceparent, started)
        .instrument(span)
        .await
}

/// [`assign_with_status`], at `traceparent` in a trace.
async fn assign_traced(
    ctx: &Context,
    principal: &CallerContext,
    input: &AssignInput,
    origin: AssignOrigin,
    under: Option<ParentRow>,
    traceparent: Option<String>,
    started: Instant,
) -> BackendResult<Assigned> {
    let Some(organization) = principal.organization else {
        return Err(BackendError::Refused(
            "Cannot assign without an organization".into(),
        ));
    };
    let resolution = match input.resolution.as_deref().filter(|r| !r.is_empty()) {
        Some(resolution) => Some(get(
            sqlx::query_scalar::<_, i64>("SELECT id FROM facade_resolution WHERE id = $1")
                .bind(parse_id(resolution)?)
                .fetch_optional(&ctx.db)
                .await?,
            "Resolution",
        )?),
        None => None,
    };
    let caller = get_caller_for_context(&ctx.db, principal).await?;

    if let Some(existing) = existing_assign(&ctx.db, caller, input, input.reference()).await? {
        check_it_is_the_same_call(&existing, input)?;
        check_the_reference_names_the_same_assign(&existing, input)?;
        return Ok(Assigned {
            task: existing.id,
            reference: existing.reference,
            created: false,
        });
    }

    if input.parent.is_some() && under.is_none() {
        return Err(does_not_exist("Task"));
    }
    let turn = turn(input.balance.as_deref())?;
    let (target, mut dependency_dict, arg_names) =
        match input.dependency.as_deref().filter(|d| !d.is_empty()) {
            Some(dependency) => {
                let holder = holder_of(ctx, organization, &input.args).await?;
                let (target, nested, names) = resolve_dependency_target(
                    ctx,
                    under.as_ref(),
                    dependency,
                    input.method.as_deref(),
                    holder,
                    &turn,
                )
                .await?;
                (target, Some(nested), names)
            }
            None => (
                resolve_direct_target(ctx, input, organization, &turn).await?,
                None,
                HashMap::new(),
            ),
        };
    let Target {
        action,
        implementation,
    } = target;

    // From here on the call is the action's own: its arguments by the action's names. The same
    // assign is still told by what it was called with.
    let called = input;
    let called_with = args_hash(&called.args);
    let named_input = if arg_names.is_empty() {
        None
    } else {
        Some(AssignInput {
            args: with_names(&input.args, &arg_names)?,
            ..input.clone()
        })
    };
    let input = named_input.as_ref().unwrap_or(input);

    // What moves a thing is given it and its route as the workflow names them: bound here.
    let carry = crate::carry::ports(&action.args);
    let mut bound_input = None;
    if let Some(ports) = &carry {
        if implementation.higher_order_for_id.is_some() {
            return Err(BackendError::Refused(
                "A higher-order implementation moves nothing.".into(),
            ));
        }
        let args = crate::carry::asked(
            &ctx.db,
            ports,
            under.as_ref().map(|parent| parent.id),
            input.dependency.as_deref(),
            &input.args,
        )
        .await?;
        bound_input = Some(AssignInput {
            args,
            ..input.clone()
        });
    }
    let input = bound_input.as_ref().unwrap_or(input);

    // The args must fit the action's ports; an action without ports accepts anything.
    if action
        .args
        .as_array()
        .is_some_and(|ports| !ports.is_empty())
    {
        let ports: Vec<ArgPortInputModel> = serde_json::from_value(action.args.clone())
            .map_err(|e| BackendError::Refused(format!("The action's ports do not parse: {e}")))?;
        validate_assignment_args(&ports, &input.args).map_err(BackendError::Refused)?;
    }
    // Kept, signed and handed over with its defaults: the action may declare others tomorrow.
    let filled_input = AssignInput {
        args: with_defaults(&input.args, &action.args),
        ..input.clone()
    };
    let input = &filled_input;
    let state_requires = input.state_requires.clone().unwrap_or_default();
    if !state_requires.is_empty() && implementation.higher_order_for_id.is_some() {
        return Err(BackendError::Refused(
            "A higher-order implementation cannot be assigned with state requirements: its wrapper runs on no agent that could test them".into(),
        ));
    }
    crate::state_requires::check(&ctx.db, implementation.agent_id, &state_requires).await?;

    let parent = under.as_ref().map(|parent| parent.id);
    let root = under.as_ref().map(|p| p.root_id.unwrap_or(p.id));
    // A root's policy is its assign's; a child's is its parent's, whatever it asks for. Only a
    // child the server makes itself (a trigger's run) may bring its own.
    let policy = match &under {
        Some(under) if !input.unheld || input.policy.is_none() => {
            if under.policy == holds::AUTO {
                holds::AUTO
            } else {
                holds::ASK
            }
        }
        _ => holds::root_policy(input.policy.as_deref())?,
    };
    // Under ASK a child an agent asks for waits, unless the user's auto list lets it through.
    let allowance = match (parent, root) {
        (Some(parent), Some(root)) if policy == holds::ASK && !input.unheld => {
            holds::allowance_for(&ctx.db, root, action.id, parent).await?
        }
        _ => None,
    };
    // What a person took over for the rest of the run is theirs to do, not to approve.
    let by_hand = under
        .as_ref()
        .and_then(|parent| {
            parent
                .taken_over
                .as_ref()?
                .get(input.dependency.as_deref()?)
        })
        .is_some();
    let held = parent.is_some()
        && policy == holds::ASK
        && !input.unheld
        && allowance.is_none()
        && !by_hand;
    let space = hinted_space(ctx, organization, input, parent).await?;

    let mut not_before = input.not_before;
    let mut delayed = scheduled_for(not_before);
    let requested = crate::bookings::checked(input.resources.as_deref().unwrap_or_default())?;
    let booker = crate::bookings::Booker {
        user: principal.user,
        coordinator: coordinates(principal),
    };
    let resources = crate::bookings::resolve(&ctx.db, organization, booker, &requested).await?;
    let triggers = input.triggers.as_deref().unwrap_or_default();
    if !triggers.is_empty() {
        let keys: Vec<String> = action
            .args
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|port| port.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect();
        crate::task_triggers::checked(triggers, &keys)?;
    }
    if delayed || !resources.is_empty() {
        check_plans_for_others(&ctx.db, principal, implementation.agent_id).await?;
    }
    // A scheduled or booking task always has a duration; one run now only when it is given.
    let (duration_seconds, duration_explicit) =
        if delayed || !resources.is_empty() || input.duration_seconds.is_some() {
            let (seconds, explicit) = task_duration(
                &ctx.db,
                input.duration_seconds,
                implementation.id,
                organization,
                &input.args,
            )
            .await?;
            (Some(seconds), explicit)
        } else {
            (None, false)
        };
    let remind_before_seconds = match input.remind_before_seconds {
        Some(seconds) if !(0..=i32::MAX as i64).contains(&seconds) => {
            return Err(BackendError::Refused(
                "remind_before_seconds must be 0 or a positive number of seconds.".into(),
            ));
        }
        seconds => seconds.map(|s| s as i32),
    };
    if !resources.is_empty() && !delayed {
        // To run now, what it books must be free now; else refused, or scheduled when it is.
        let seconds = i64::from(duration_seconds.unwrap_or(DEFAULT_DURATION_SECONDS));
        let now = Utc::now();
        let free =
            crate::bookings::first_free(&ctx.db, organization, &resources, now, seconds).await?;
        if free > now {
            match input.schedule_policy.as_deref() {
                None | Some("NOW_ONLY") => {
                    return Err(BackendError::Refused(format!(
                        "What this task books is taken until {}: schedule it, or assign with schedule_policy ALLOW_SCHEDULE.",
                        free.to_rfc3339()
                    )))
                }
                Some("ALLOW_SCHEDULE") => {
                    not_before = Some(free);
                    delayed = true;
                }
                Some(other) => {
                    return Err(BackendError::Refused(format!(
                        "schedule_policy is NOW_ONLY or ALLOW_SCHEDULE, not {other:?}."
                    )))
                }
            }
        }
    }
    let hooks = input.hooks.clone().unwrap_or_default();
    if delayed && !hooks.is_empty() {
        return Err(BackendError::Refused(
            "A delayed task (not_before in the future) cannot carry hooks".into(),
        ));
    }
    if held && !hooks.is_empty() {
        return Err(BackendError::Refused(
            "A held child (its run's policy is ASK) cannot carry hooks: they would run before anyone approved it".into(),
        ));
    }

    // What an ephemeral task calls goes when it goes.
    let ephemeral = under.as_ref().is_some_and(|parent| parent.ephemeral)
        || input.ephemeral.unwrap_or(false)
        || match origin.schedule {
            Some(schedule) => {
                sqlx::query_scalar("SELECT ephemeral_runs FROM facade_schedule WHERE id = $1")
                    .bind(schedule)
                    .fetch_one(&ctx.db)
                    .await?
            }
            None => false,
        };

    if implementation.higher_order_for_id.is_some() {
        if delayed {
            return Err(BackendError::Refused(
                "Higher-order implementations cannot be assigned with a future not_before".into(),
            ));
        }
        if !resources.is_empty() {
            return Err(BackendError::Refused(
                "Higher-order implementations cannot book resources".into(),
            ));
        }
        return assign_higher_order(
            ctx,
            principal,
            input,
            &action,
            &implementation,
            caller,
            under.as_ref(),
            Settled {
                called,
                policy,
                held,
                allowance,
                space,
                ephemeral,
            },
            started,
        )
        .await;
    }

    let acted_on = acted_on_from_args(&input.args, &action.args);
    let reference = input
        .reference()
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    if dependency_dict.is_none() {
        let overwrites = input.dependencies.as_deref().unwrap_or_default();
        dependency_dict = Some(Value::Object(
            if implementation.has_dependencies || !overwrites.is_empty() {
                build_dependency_dict(ctx, implementation.id, principal, overwrites).await?
            } else {
                Map::new()
            },
        ));
    }
    // Teaching is setup, not something a run waits for. What a run calls was looked at with it.
    let in_a_run = under.is_some() && input.dependency.is_some();
    if let (false, true, Some(bound)) =
        (in_a_run, implementation.has_dependencies, &dependency_dict)
    {
        let missing =
            crate::routes::missing(&ctx.db, implementation.id, implementation.agent_id, bound)
                .await?;
        if !missing.is_empty() {
            return Err(BackendError::Refused(format!(
                "It cannot start yet. {}",
                missing.join(" ")
            )));
        }
    }
    // What its agent is handed: the call's args, a carry's route bound once it can be used.
    let mut args = input.args.clone();
    // What it waits on (RFC-2): run now, it is due now, and the due sweep holds it with what
    // is missing (a place, a person's confirmation) or hands it over.
    if !delayed && !held {
        let unconfirmed = resources
            .iter()
            .any(|booked| booked.must_confirm && booked.answer != Some("ACCEPTED"));
        let bindings = crate::place_requires::Bindings::of(
            dependency_dict.as_ref().unwrap_or(&Value::Null),
            Some(implementation.agent_id),
        );
        let unmet = match &implementation.place_requires {
            Some(requirements) => !crate::place_requires::unmet(&ctx.db, requirements, &bindings)
                .await?
                .is_empty(),
            None => false,
        };
        // A move along a route not usable yet (untaught, stale, in the way).
        let route_unmet = match (&carry, parent) {
            // Its place is picked when it is handed over, one move at a time.
            (Some(ports), Some(_)) if crate::carry::open_ended(ports, &args) => true,
            (Some(ports), Some(parent)) => {
                match crate::carry::bind(&ctx.db, ports, parent, implementation.agent_id, &args)
                    .await?
                {
                    Ok(bound) if !unconfirmed && !unmet => {
                        crate::carry::fill(&mut args, &bound);
                        false
                    }
                    Ok(_) => false, // bound when it is handed over
                    Err(_) => true,
                }
            }
            _ => false,
        };
        if unconfirmed || unmet || route_unmet {
            if !hooks.is_empty() {
                return Err(BackendError::Refused(
                    "A task that waits on a place or a confirmation cannot carry hooks".into(),
                ));
            }
            not_before = Some(Utc::now());
            delayed = true;
        }
    }
    let on_lost = lost_policy(ctx, input.on_lost.as_deref(), implementation.id).await?;
    if input.max_resumes.is_some_and(|limit| limit < 0) {
        return Err(BackendError::Refused(
            "max_resumes cannot be negative.".into(),
        ));
    }
    let row = NewTask {
        on_lost,
        max_resumes: input.max_resumes,
        args: args.clone(),
        args_hash: Some(called_with),
        parent,
        parent_step: parent.and(input.parent_step),
        call_key: parent.and(input.call_key.clone()),
        root,
        acted_on,
        capture: input.capture.unwrap_or(false),
        step: input.step.unwrap_or(false),
        code_hash: implementation.code_hash.clone(),
        dependency: input.dependency.clone(),
        dependency_method: input.method.clone(),
        resolution,
        dependencies: dependency_dict.unwrap_or(Value::Null),
        dispatched_at: (!delayed && !held).then(Utc::now),
        dispatch_attempts: if delayed || held { 0 } else { 1 },
        not_before: if delayed { not_before } else { None },
        schedule: origin.schedule,
        ephemeral,
        signal: origin.signal,
        trigger: origin.trigger,
        trigger_depth: origin.trigger_depth,
        policy,
        held,
        state_requires: state_requires.clone(),
        space,
        traceparent: traceparent.clone(),
        duration_seconds,
        duration_explicit,
        remind_before_seconds: remind_before_seconds.filter(|_| delayed),
        ..NewTask::new(
            action.id,
            implementation.id,
            implementation.agent_id,
            caller,
            reference.clone(),
        )
    };

    // Row and token are one transaction: a token the policy refuses rolls the row back.
    let stages = Stages::resolved(started);
    let mut tx = ctx.db.begin().await?;
    let saved = match row.insert(&mut tx).await {
        Ok(saved) => saved,
        Err(e) if is_unique_violation(&e) => {
            drop(tx);
            return lost_reference_race(ctx, caller, called, &reference, e).await;
        }
        Err(e) => return Err(e.into()),
    };
    let task = saved.id;
    tracing::Span::current().record("task", task);
    crate::trace::measures::assigned();
    crate::bookings::insert(&mut tx, task, organization, &resources).await?;
    crate::task_triggers::insert(&mut tx, task, caller, triggers).await?;
    let done_for = under.as_ref().map(|parent| &parent.root);
    let token = mint_token(
        &ctx.settings,
        &MintTask {
            id: task,
            parent_id: parent,
            args: &args,
        },
        &implementation.executor(&action),
        done_for,
        principal,
        None,
    )?;
    let assigner = assigner(done_for, &principal.user_sub);
    let held_events = match (held || allowance.is_some(), parent, root) {
        (true, Some(parent), Some(root)) => {
            holds::record_asked_child(
                allowance,
                &mut tx,
                &HeldChild {
                    task,
                    parent,
                    root,
                    action: &action,
                    agent: implementation.agent_id,
                    args: &input.args,
                    prompt: input.prompt.as_ref(),
                },
            )
            .await?
        }
        _ => vec![],
    };
    let handover = if delayed || held {
        None
    } else {
        let assign = Assign {
            id: None,
            interface: implementation.interface.clone(),
            task: task.to_string(),
            root: root.map(|r| r.to_string()),
            parent: parent.map(|p| p.to_string()),
            resolution: resolution.map(|r| r.to_string()),
            step: input.step,
            capture: Some(input.capture.unwrap_or(false)),
            reference: Some(reference.clone()),
            args,
            message: None,
            user: principal.user_sub.clone(),
            assigner,
            org: principal
                .organization_identifier
                .clone()
                .unwrap_or_default(),
            action: action.hash.clone(),
            implementation: implementation.id.to_string(),
            token,
            traceparent,
            resume: None,
            state_requires,
            held_locks: crate::locks::under(&mut *tx, parent, implementation.agent_id).await?,
        };
        let (agent, kind) = (implementation.agent_id, &implementation.agent_kind);
        let handover = transport::hand_over_to(&mut tx, agent, kind, assign).await?;
        Some((task, agent, handover))
    };
    commit(tx, caller).await?;
    let stages = stages.written();
    tell(ctx, handover, async {
        if held_events.is_empty() {
            signals::task_created(ctx, saved, organization).await;
            return;
        }
        signals::task_saved(ctx, task, true).await;
        for event in held_events {
            signals::task_event_created(ctx, event).await;
        }
    })
    .await;
    stages.told(task);

    if delayed || held {
        return Ok(Assigned {
            task,
            reference,
            created: true,
        });
    }

    for hook in hooks.iter().filter(|hook| hook.kind == "INIT") {
        // A stateful hook is the parent's own agent's to run: the state it reads or changes is
        // that agent's. One the agent does not implement is refused like any stateful action
        // named by itself.
        let own: Option<i64> = sqlx::query_scalar(
            "SELECT i.id FROM facade_implementation i JOIN facade_action ac ON ac.id = i.action_id
              WHERE ac.hash = $1 AND ac.organization_id = $2 AND ac.stateful AND i.agent_id = $3
              ORDER BY i.id LIMIT 1",
        )
        .bind(&hook.hash)
        .bind(organization)
        .bind(implementation.agent_id)
        .fetch_optional(&ctx.db)
        .await?;
        let hook_input = AssignInput {
            action_hash: own.is_none().then(|| hook.hash.clone()),
            implementation: own.map(|id| id.to_string()),
            parent: Some(task.to_string()),
            args: json!({"task": task.to_string()})
                .as_object()
                .unwrap()
                .clone(),
            // Scoped to the parent: a constant reference would dedupe across tasks' hooks.
            reference: Some(format!("init_hook_0_{task}")),
            // The server's own child: nobody asked for it, so nobody approves it.
            unheld: true,
            ..AssignInput::default()
        };
        Box::pin(assign_with_status(
            ctx,
            principal,
            &hook_input,
            AssignOrigin::default(),
        ))
        .await?;
    }

    Ok(Assigned {
        task,
        reference,
        created: true,
    })
}

/// The task another backend created for this very assign a moment ago (`_lost_reference_race`),
/// after the insert hit a unique constraint. None means the violation was about something else.
async fn lost_reference_race(
    ctx: &Context,
    caller: i64,
    input: &AssignInput,
    reference: &str,
    error: sqlx::Error,
) -> BackendResult<Assigned> {
    match existing_assign(&ctx.db, caller, input, Some(reference)).await? {
        Some(winner) => {
            check_the_reference_names_the_same_assign(&winner, input)?;
            Ok(Assigned {
                task: winner.id,
                reference: winner.reference,
                created: false,
            })
        }
        None => Err(error.into()),
    }
}

/// What an assign settled before it turned out to be a higher-order one.
struct Settled<'a> {
    /// The assign as it was called, before its arguments were named.
    called: &'a AssignInput,
    policy: &'static str,
    held: bool,
    allowance: Option<holds::Allowance>,
    space: Option<i64>,
    ephemeral: bool,
}

/// How long the stages of an assign took: finding out what to do (`resolve`), its transaction
/// (`write`), and waking the agent and telling the watchers (`tell`).
struct Stages {
    since: Instant,
    resolve: Duration,
    write: Duration,
}

impl Stages {
    fn resolved(started: Instant) -> Self {
        Self {
            since: Instant::now(),
            resolve: started.elapsed(),
            write: Duration::ZERO,
        }
    }

    fn written(self) -> Self {
        Self {
            since: Instant::now(),
            write: self.since.elapsed(),
            ..self
        }
    }

    fn told(self, task: i64) {
        let tell = self.since.elapsed();
        crate::trace::measures::assign_stages(self.resolve, self.write, tell);
        tracing::debug!(task, resolve = ?self.resolve, write = ?self.write, ?tell, "assigned");
    }
}

/// A higher-order task (`_assign_higher_order`): a virtual wrapper that is never sent to an
/// agent, and a child on the lower implementation's agent that runs it. Its events are unfolded
/// back onto the wrapper (`persist::transitions::unfold_to_higher_order`).
#[allow(clippy::too_many_arguments)]
async fn assign_higher_order(
    ctx: &Context,
    principal: &CallerContext,
    input: &AssignInput,
    higher_action: &ActionRow,
    higher: &ImplementationRow,
    caller: i64,
    under: Option<&ParentRow>,
    settled: Settled<'_>,
    started: Instant,
) -> BackendResult<Assigned> {
    let Settled {
        called,
        policy,
        held,
        allowance,
        space,
        ephemeral,
    } = settled;
    let parent = under.map(|parent| parent.id);
    let root = under.map(|p| p.root_id.unwrap_or(p.id));
    let config = &higher.higher_order_config;
    let Target {
        action: lower_action,
        implementation: lower,
    } = target(
        ctx,
        higher
            .higher_order_for_id
            .expect("a higher-order implementation"),
    )
    .await?;
    if crate::carry::ports(&lower_action.args).is_some() {
        return Err(BackendError::Refused(
            "An action that carries a thing is called by a workflow itself, not through another."
                .into(),
        ));
    }
    if !lower.agent_available {
        return Err(BackendError::Refused(format!(
            "Agent for lower implementation {} is not available",
            lower.interface
        )));
    }

    let higher_dependencies = build_dependency_dict(
        ctx,
        higher.id,
        principal,
        input.dependencies.as_deref().unwrap_or_default(),
    )
    .await?;
    let lower_args = build_lower_args(config, &input.args).map_err(BackendError::Refused)?;
    let lower_called_with = args_hash(&lower_args);
    let lower_args = with_defaults(&lower_args, &lower_action.args);
    let lower_dependencies =
        build_lower_dependencies(config, &higher_dependencies).map_err(BackendError::Refused)?;
    let reference = input
        .reference()
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);

    let wrapper = NewTask {
        args: input.args.clone(),
        args_hash: Some(args_hash(&called.args)),
        parent,
        parent_step: parent.and(input.parent_step),
        call_key: parent.and(input.call_key.clone()),
        root,
        acted_on: acted_on_from_args(&input.args, &higher_action.args),
        capture: input.capture.unwrap_or(false),
        dependencies: Value::Object(higher_dependencies),
        policy,
        held,
        space,
        ephemeral,
        ..NewTask::new(
            higher.action_id,
            higher.id,
            higher.agent_id,
            caller,
            reference.clone(),
        )
    };

    // Wrapper, child and the child's token are one transaction: a wrapper without its child
    // could never be finished by anyone. The wrapper carries the reference the constraints guard.
    let stages = Stages::resolved(started);
    let mut tx = ctx.db.begin().await?;
    let higher_saved = match wrapper.insert(&mut tx).await {
        Ok(saved) => saved,
        Err(e) if is_unique_violation(&e) => {
            drop(tx);
            return lost_reference_race(ctx, caller, called, &reference, e).await;
        }
        Err(e) => return Err(e.into()),
    };
    let higher_task = higher_saved.id;
    let lower_root = root.unwrap_or(higher_task);
    let child = NewTask {
        args: lower_args.clone(),
        args_hash: Some(lower_called_with),
        reference: uuid::Uuid::new_v4().to_string(),
        parent: Some(higher_task),
        root: Some(lower_root),
        is_higher_order_child: true,
        acted_on: acted_on_from_args(&lower_args, &lower_action.args),
        code_hash: lower.code_hash.clone(),
        step: input.step.unwrap_or(false),
        dependencies: Value::Object(lower_dependencies),
        // A held wrapper's child waits with it: it is sent when the wrapper is approved.
        dispatched_at: (!held).then(Utc::now),
        dispatch_attempts: if held { 0 } else { 1 },
        policy,
        held,
        ephemeral,
        ..NewTask::new(
            lower.action_id,
            lower.id,
            lower.agent_id,
            caller,
            String::new(),
        )
    };
    let lower_saved = child.insert(&mut tx).await?;
    let lower_task = lower_saved.id;
    // The wrapper is no hop of its own: the child's root is the wrapper's, or the wrapper.
    let done_for = match under {
        Some(parent) => parent.root.clone(),
        None => Root::created_by(principal, higher_task),
    };
    let token = mint_token(
        &ctx.settings,
        &MintTask {
            id: lower_task,
            parent_id: Some(higher_task),
            args: &lower_args,
        },
        &lower.executor(&lower_action),
        Some(&done_for),
        principal,
        None,
    )?;
    let assigner = assigner(Some(&done_for), &principal.user_sub);
    let held_events = match (held || allowance.is_some(), parent, root) {
        (true, Some(parent), Some(root)) => {
            holds::record_asked_child(
                allowance,
                &mut tx,
                &HeldChild {
                    task: higher_task,
                    parent,
                    root,
                    action: higher_action,
                    agent: higher.agent_id,
                    args: &input.args,
                    prompt: input.prompt.as_ref(),
                },
            )
            .await?
        }
        _ => vec![],
    };
    let handover = if held {
        None
    } else {
        let assign = Assign {
            id: None,
            interface: lower.interface.clone(),
            task: lower_task.to_string(),
            root: Some(lower_root.to_string()),
            parent: Some(higher_task.to_string()),
            resolution: None,
            step: input.step,
            capture: Some(false),
            reference: Some(child.reference.clone()),
            args: lower_args,
            message: None,
            user: principal.user_sub.clone(),
            assigner,
            org: principal
                .organization_identifier
                .clone()
                .unwrap_or_default(),
            action: lower_action.hash.clone(),
            implementation: lower.id.to_string(),
            token,
            // A higher-order pair is in no trace yet.
            traceparent: None,
            resume: None,
            // Refused on a higher-order assign (see `assign_with_status`).
            state_requires: vec![],
            held_locks: crate::locks::under(&mut *tx, parent, lower.agent_id).await?,
        };
        let handover =
            transport::hand_over_to(&mut tx, lower.agent_id, &lower.agent_kind, assign).await?;
        Some((lower_task, lower.agent_id, handover))
    };
    commit(tx, caller).await?;
    let stages = stages.written();
    tell(ctx, handover, async {
        if held_events.is_empty() {
            let organization = principal.organization.unwrap_or_default();
            signals::task_created(ctx, higher_saved, organization).await;
            signals::task_created(ctx, lower_saved, organization).await;
            return;
        }
        signals::task_saved(ctx, higher_task, true).await;
        signals::task_saved(ctx, lower_task, true).await;
        for event in held_events {
            signals::task_event_created(ctx, event).await;
        }
    })
    .await;
    stages.told(higher_task);

    Ok(Assigned {
        task: higher_task,
        reference,
        created: true,
    })
}

// ---------------------------------------------------------------------------------------------
// lifecycle controls
// ---------------------------------------------------------------------------------------------

/// A lifecycle control: what is instructed, the `-ING` event it records, and the frame it sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Cancel,
    Interrupt,
    Pause,
    /// With `step`, stop again at the next pausepoint.
    Resume {
        step: bool,
    },
}

impl Control {
    /// `TaskInstructKind`.
    pub fn instruct_kind(self) -> &'static str {
        match self {
            Control::Cancel => "CANCEL",
            Control::Interrupt => "INTERRUPT",
            Control::Pause => "PAUSE",
            Control::Resume { .. } => "RESUME",
        }
    }

    fn inging_kind(self) -> &'static str {
        match self {
            Control::Cancel => "CANCELLING",
            Control::Interrupt => "INTERRUPTING",
            Control::Pause => "PAUSING",
            Control::Resume { .. } => "RESUMING",
        }
    }

    /// What a cancel / interrupt of a still-delayed task settles it as (`_WAITING_OUTCOME`).
    fn waiting_outcome(self) -> Option<&'static str> {
        match self {
            Control::Cancel => Some("CANCELLED"),
            Control::Interrupt => Some("INTERRUPTED"),
            _ => None,
        }
    }

    /// Interrupt reaches every still-running descendant; the others only the task.
    fn propagates(self) -> bool {
        self == Control::Interrupt
    }

    fn message(self, task: String) -> ToAgent {
        match self {
            Control::Cancel => ToAgent::Cancel { task },
            Control::Interrupt => ToAgent::Interrupt { task },
            Control::Pause => ToAgent::Pause { task },
            Control::Resume { step } => ToAgent::Resume { task, step },
        }
    }
}

/// `control_deadline_seconds`, as the deadline an interrupt arms: an interrupt nobody confirmed
/// is finalized by the server, which then stops waiting.
///
/// A cancel arms none. Turning an unconfirmed cancel into an interrupt is a decision, and it is
/// the caller's: it asks for it with the cancel (`CANCEL_REQUEST`'s `auto_interrupt`, a
/// postman's `escalate_to_interrupt`), or it does not happen.
fn control_deadline(ctx: &Context, control: Control) -> Option<DateTime<Utc>> {
    let deadline = ctx.settings.control_deadline;
    (deadline > Duration::ZERO && matches!(control, Control::Interrupt))
        .then(|| Utc::now() + chrono::Duration::from_std(deadline).unwrap_or(chrono::Duration::MAX))
}

#[derive(Debug, sqlx::FromRow)]
struct LockedTask {
    is_done: bool,
    not_before: Option<DateTime<Utc>>,
    dispatch_attempts: i16,
    picked_up_at: Option<DateTime<Utc>>,
    latest_event_kind: String,
    human: bool,
}

/// The request phase of a two-phase lifecycle op (`_request_control`): per target, under its row
/// lock, `latest_instruct_kind`, the deadline, the `-ING` event and a `TaskInstruct` row, then
/// the control frame, best effort. A delayed task that was never handed over is settled here.
/// `caller` is `None` only on internal paths, which are trusted.
pub async fn request_control(
    ctx: &Context,
    task: &str,
    control: Control,
    caller: Option<i64>,
) -> BackendResult<i64> {
    let task_id = parse_id(task)?;
    let (is_done, organization, kind): (bool, i64, String) = get(
        sqlx::query_as(
            "SELECT t.is_done, a.organization_id, t.latest_event_kind FROM facade_task t
               JOIN facade_agent a ON a.id = t.agent_id WHERE t.id = $1",
        )
        .bind(task_id)
        .fetch_optional(&ctx.db)
        .await?,
        "Task",
    )?;
    if let Some(caller) = caller {
        let caller_organization: i64 =
            sqlx::query_scalar("SELECT organization_id FROM facade_caller WHERE id = $1")
                .bind(caller)
                .fetch_one(&ctx.db)
                .await?;
        if caller_organization != organization {
            return Err(BackendError::Forbidden(format!(
                "Task {task} is not in your organization."
            )));
        }
    }
    if is_done {
        return Err(BackendError::Refused("Task is already terminal".into()));
    }
    if kind == "HELD" && matches!(control, Control::Pause | Control::Resume { .. }) {
        return Err(BackendError::Refused(format!(
            "Task {task} is held for a decision: decide it, or cancel it."
        )));
    }

    let mut targets: Vec<(i64, i64)> = vec![
        sqlx::query_as("SELECT id, agent_id FROM facade_task WHERE id = $1")
            .bind(task_id)
            .fetch_one(&ctx.db)
            .await?,
    ];
    if control.propagates() {
        targets.extend(
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT id, agent_id FROM facade_task WHERE root_id = $1 AND is_done = false ORDER BY id",
            )
            .bind(task_id)
            .fetch_all(&ctx.db)
            .await?,
        );
    }
    if control.waiting_outcome().is_some() {
        // A child still held for a decision has no agent to wind it down: it ends with its
        // parent's cancel or interrupt, now, rather than waiting for the parent to confirm.
        let held: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT id, agent_id FROM facade_task
              WHERE parent_id = $1 AND latest_event_kind = 'HELD' AND is_done = false
                AND dispatch_attempts = 0 AND picked_up_at IS NULL ORDER BY id",
        )
        .bind(task_id)
        .fetch_all(&ctx.db)
        .await?;
        for held in held {
            if !targets.contains(&held) {
                targets.push(held);
            }
        }
    }

    // A move done once more is its repeat's to wind down: that ends for it.
    let repeats: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT p.id, t.id FROM facade_task t JOIN facade_task p ON p.id = t.parent_id
          WHERE p.id = ANY($1) AND t.is_higher_order_child AND NOT t.is_done
            AND t.implementation_id = p.implementation_id",
    )
    .bind(targets.iter().map(|(id, _)| *id).collect::<Vec<_>>())
    .fetch_all(&ctx.db)
    .await?;
    for (of, repeat) in repeats {
        let named = targets.iter().any(|(id, _)| *id == repeat);
        targets.retain(|(id, _)| *id != of || !named);
        // The same agent runs both.
        for target in targets.iter_mut().filter(|(id, _)| *id == of) {
            target.0 = repeat;
        }
    }

    let interrupt_at = control_deadline(ctx, control);
    for (target, agent) in targets {
        control_target(ctx, target, agent, control, caller, interrupt_at).await?;
    }
    Ok(task_id)
}

/// One target of a control, under its row lock; `false` when it was already done.
async fn control_target(
    ctx: &Context,
    target: i64,
    agent: i64,
    control: Control,
    caller: Option<i64>,
    interrupt_at: Option<DateTime<Utc>>,
) -> BackendResult<bool> {
    // Re-read under the row lock: another backend may have finished the task since.
    let mut tx = ctx.db.begin().await?;
    let locked: Option<LockedTask> = sqlx::query_as(
        "SELECT t.is_done, t.not_before, t.dispatch_attempts, t.picked_up_at, t.latest_event_kind,
                COALESCE(a.kind = 'HUMAN', false) AS human
           FROM facade_task t LEFT JOIN facade_agent a ON a.id = t.agent_id
          WHERE t.id = $1 FOR UPDATE OF t",
    )
    .bind(target)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(locked) = locked.filter(|l| !l.is_done) else {
        return Ok(false);
    };
    // A person's task: nobody to confirm a control, so it settles here or not at all.
    if locked.human && control.waiting_outcome().is_none() {
        return Err(BackendError::Refused(
            "A task in a person's inbox can be cancelled or interrupted, not paused or resumed"
                .into(),
        ));
    }
    // Never handed over: a delayed task not due yet, or a child still held for a decision.
    let still_waiting = locked.human
        || (locked.dispatch_attempts == 0
            && locked.picked_up_at.is_none()
            && (locked.not_before.is_some() || locked.latest_event_kind == "HELD"));
    if let Some(outcome) = control.waiting_outcome().filter(|_| still_waiting) {
        // Never handed over: no agent has it, nobody to confirm. Settle it, send nothing.
        sqlx::query(
            "UPDATE facade_task SET latest_instruct_kind = $2, latest_event_kind = $3,
                    is_done = true, finished_at = now(), revision = revision + 1, updated_at = now()
              WHERE id = $1",
        )
        .bind(target)
        .bind(control.instruct_kind())
        .bind(outcome)
        .execute(&mut *tx)
        .await?;
        let settled = if locked.latest_event_kind == "HELD" {
            "Settled while it was held."
        } else if locked.human {
            "Settled in a person's inbox."
        } else {
            "Settled before it was due — never dispatched."
        };
        let event = insert_event(
            &mut *tx,
            target,
            outcome,
            &NewEvent::default().with_message(Some(settled.into())),
        )
        .await?;
        let lower = if locked.latest_event_kind == "HELD" {
            holds::settle_held_lower(&mut tx, target, outcome).await?
        } else {
            None
        };
        insert_instruct(&mut tx, target, control, caller).await?;
        tx.commit().await?;
        signals::task_saved(ctx, target, false).await;
        if let Some(lower) = lower {
            signals::task_saved(ctx, lower, false).await;
        }
        signals::task_event_created(ctx, event).await;
        return Ok(true);
    }
    sqlx::query(
        "UPDATE facade_task SET latest_instruct_kind = $2, interrupt_at = $3,
                revision = revision + 1, updated_at = now()
          WHERE id = $1",
    )
    .bind(target)
    .bind(control.instruct_kind())
    .bind(interrupt_at)
    .execute(&mut *tx)
    .await?;
    let event = insert_event(
        &mut *tx,
        target,
        control.inging_kind(),
        &NewEvent::default(),
    )
    .await?;
    insert_instruct(&mut tx, target, control, caller).await?;
    tx.commit().await?;
    signals::task_saved(ctx, target, false).await;
    signals::task_event_created(ctx, event).await;
    if !transport::broadcast(ctx, agent, control.message(target.to_string()), false).await {
        tracing::error!(
            task = target,
            agent,
            "could not deliver {} for task {target} to agent {agent}",
            control.instruct_kind()
        );
    }
    Ok(true)
}

async fn insert_instruct(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    task: i64,
    control: Control,
    caller: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO facade_taskinstruct (task_id, kind, caller_id) VALUES ($1, $2, $3)")
        .bind(task)
        .bind(control.instruct_kind())
        .bind(caller)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Forceful: reaches every still-running descendant; each confirms on its own.
pub async fn interrupt(ctx: &Context, task: &str, caller: Option<i64>) -> BackendResult<i64> {
    request_control(ctx, task, Control::Interrupt, caller).await
}

// ---------------------------------------------------------------------------------------------
// agents
// ---------------------------------------------------------------------------------------------

/// An agent inside the requesting organization, or refused as if missing (`_agent_in_org`,
/// `scoped_get`): these ops are destructive to a running deployment.
async fn agent_in_org(ctx: &Context, organization: i64, agent: &str) -> BackendResult<i64> {
    let id = parse_id(agent)?;
    sqlx::query_scalar("SELECT id FROM facade_agent WHERE id = $1 AND organization_id = $2")
        .bind(id)
        .bind(organization)
        .fetch_optional(&ctx.db)
        .await?
        .ok_or_else(|| BackendError::Forbidden(format!("No Agent {agent} in this organization.")))
}

/// Cancel or interrupt every unfinished task of an agent; the tasks acted on. Only the agent's
/// owner or an organization admin may. A task already told the same, or a cancel of one being
/// interrupted (it would disarm the interrupt's deadline), is skipped.
pub async fn control_agent_tasks(
    ctx: &Context,
    principal: &CallerContext,
    agent: &str,
    control: Control,
) -> BackendResult<Vec<i64>> {
    let organization = principal
        .organization
        .ok_or_else(|| BackendError::Forbidden("The principal has no organization.".into()))?;
    let agent_id = agent_in_org(ctx, organization, agent).await?;
    let owner: i64 = sqlx::query_scalar("SELECT user_id FROM facade_agent WHERE id = $1")
        .bind(agent_id)
        .fetch_one(&ctx.db)
        .await?;
    if owner != principal.user && !principal.roles.iter().any(|r| r == ADMIN_ROLE) {
        return Err(BackendError::Forbidden(format!(
            "Only the owner of agent {agent} or an organization admin may stop all its tasks."
        )));
    }
    let caller = get_caller_for_context(&ctx.db, principal).await?;
    let kind = control.instruct_kind();
    let own: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT id, agent_id FROM facade_task
          WHERE agent_id = $1 AND is_done = false
            AND latest_instruct_kind IS DISTINCT FROM $2
            AND NOT ($2 = 'CANCEL' AND latest_instruct_kind = 'INTERRUPT')
          ORDER BY id",
    )
    .bind(agent_id)
    .bind(kind)
    .fetch_all(&ctx.db)
    .await?;
    let ids: Vec<i64> = own.iter().map(|(id, _)| *id).collect();
    // What `request_control` reaches from each: held children, and for an interrupt every
    // open descendant.
    let reached: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT id, agent_id FROM facade_task
          WHERE is_done = false AND latest_instruct_kind IS DISTINCT FROM $2
            AND NOT ($2 = 'CANCEL' AND latest_instruct_kind = 'INTERRUPT')
            AND ((parent_id = ANY($1) AND latest_event_kind = 'HELD'
                  AND dispatch_attempts = 0 AND picked_up_at IS NULL)
                 OR ($3 AND root_id = ANY($1)))
          ORDER BY id",
    )
    .bind(&ids)
    .bind(kind)
    .bind(control.propagates())
    .fetch_all(&ctx.db)
    .await?;
    let mut seen = std::collections::HashSet::new();
    let interrupt_at = control_deadline(ctx, control);
    let mut acted = Vec::new();
    for (target, agent) in own.into_iter().chain(reached) {
        if seen.insert(target)
            && control_target(ctx, target, agent, control, Some(caller), interrupt_at).await?
        {
            acted.push(target);
        }
    }
    Ok(acted)
}

/// Tell the agent to reconnect (`bounce`).
pub async fn bounce(ctx: &Context, organization: i64, agent: &str) -> BackendResult<i64> {
    let agent = agent_in_org(ctx, organization, agent).await?;
    transport::order_connection(ctx, agent, ToAgent::Bounce { duration: None }).await;
    Ok(agent)
}

/// Block the agent and kick it (`block`); a blocked agent's `REGISTER` is refused.
pub async fn block(
    ctx: &Context,
    organization: i64,
    agent: &str,
    reason: Option<String>,
) -> BackendResult<i64> {
    let agent = agent_in_org(ctx, organization, agent).await?;
    set_blocked(ctx, agent, true).await?;
    transport::order_connection(ctx, agent, ToAgent::Kick { reason }).await;
    Ok(agent)
}

/// Unblock the agent (`unblock`).
pub async fn unblock(ctx: &Context, organization: i64, agent: &str) -> BackendResult<i64> {
    let agent = agent_in_org(ctx, organization, agent).await?;
    set_blocked(ctx, agent, false).await?;
    Ok(agent)
}

async fn set_blocked(ctx: &Context, agent: i64, blocked: bool) -> BackendResult<()> {
    sqlx::query("UPDATE facade_agent SET blocked = $2 WHERE id = $1")
        .bind(agent)
        .bind(blocked)
        .execute(&ctx.db)
        .await?;
    signals::agent_saved(ctx, agent, false).await;
    Ok(())
}

/// Tell the agent to disconnect and stay away (`kick`).
pub async fn kick(
    ctx: &Context,
    organization: i64,
    agent: &str,
    reason: Option<String>,
) -> BackendResult<i64> {
    let agent = agent_in_org(ctx, organization, agent).await?;
    tracing::info!(
        "Agent {agent} is kicked: {}",
        reason.as_deref().unwrap_or("no reason given")
    );
    transport::order_connection(ctx, agent, ToAgent::Kick { reason }).await;
    Ok(agent)
}

/// Tell each holding agent to drop the named drawers (`collect`). A drawer is named by its pk
/// or its resource id (`registration.resolve_drawers`), only the organization's are resolved,
/// and each agent is told the reference it uses: the id it minted, else the pk
/// (`registration.collect_reference`).
pub async fn collect(
    ctx: &Context,
    organization: i64,
    drawers: &[String],
) -> BackendResult<Vec<String>> {
    let numeric: Vec<i64> = drawers.iter().filter_map(|d| d.parse().ok()).collect();
    let found: Vec<(i64, i64, Option<String>, bool)> = sqlx::query_as(
        "SELECT s.agent_id, d.id, d.resource_id, d.agent_minted
           FROM facade_memorydrawer d JOIN facade_memoryshelve s ON s.id = d.shelve_id
          WHERE s.organization_id = $1 AND (d.resource_id = ANY($2) OR d.id = ANY($3))
          ORDER BY s.agent_id, d.id",
    )
    .bind(organization)
    .bind(drawers)
    .bind(&numeric)
    .fetch_all(&ctx.db)
    .await?;
    let mut by_agent: std::collections::BTreeMap<i64, std::collections::BTreeSet<String>> =
        Default::default();
    for (agent, id, resource_id, agent_minted) in found {
        let reference = match resource_id.filter(|r| agent_minted && !r.is_empty()) {
            Some(resource_id) => resource_id,
            None => id.to_string(),
        };
        by_agent.entry(agent).or_default().insert(reference);
    }
    for (agent, references) in by_agent {
        tracing::debug!(agent, "collecting {} drawer(s)", references.len());
        transport::broadcast(
            ctx,
            agent,
            ToAgent::Collect {
                drawers: references.into_iter().collect(),
            },
            false,
        )
        .await;
    }
    Ok(drawers.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acted_on_names_structure_args() {
        let ports = json!([
            {"key": "image", "kind": "STRUCTURE", "identifier": "@mikro/image"},
            {"key": "label", "kind": "STRUCTURE", "identifier": "@mikro/label"},
            {"key": "n", "kind": "INT"},
        ]);
        let args =
            json!({"image": {"__identifier": "@mikro/image", "object": 5}, "label": "7", "n": 1});
        assert_eq!(
            acted_on_from_args(args.as_object().unwrap(), &ports),
            vec!["@mikro/image:5", "@mikro/label:7"]
        );
    }

    #[test]
    fn acted_on_reads_open_ports_and_lists() {
        let ports = json!([
            {"key": "about", "kind": "LIST", "children": [
                {"key": "...", "kind": "STRUCTURE", "identifier": "*"},
            ]},
            {"key": "one", "kind": "STRUCTURE", "identifier": "*"},
        ]);
        let args = json!({
            "about": [
                {"__identifier": "@mikro/image", "object": "1"},
                {"__identifier": "@mikro/entity", "object": "2"},
            ],
            "one": "3",
        });
        // A bare id on an open port names no structure.
        assert_eq!(
            acted_on_from_args(args.as_object().unwrap(), &ports),
            vec!["@mikro/image:1", "@mikro/entity:2"]
        );
    }

    #[test]
    fn an_empty_arg_runs_with_its_default() {
        let ports = json!([
            {"key": "threshold", "kind": "FLOAT", "nullable": true, "default": 0.4},
            {"key": "left_out", "kind": "INT", "nullable": true, "default": 3},
            {"key": "given", "kind": "BOOL", "nullable": true, "default": true},
            {"key": "diameter", "kind": "FLOAT", "nullable": true, "default": null},
        ]);
        let args = json!({"threshold": null, "given": false, "diameter": null});
        assert_eq!(
            Value::Object(with_defaults(args.as_object().unwrap(), &ports)),
            json!({"threshold": 0.4, "left_out": 3, "given": false, "diameter": null})
        );
    }

    #[test]
    fn a_call_key_must_name_the_same_call() {
        let existing = ExistingRow {
            id: 1,
            reference: "r".into(),
            call_key: Some("k".into()),
            action_id: 3,
            implementation_id: Some(4),
            action_hash: "h".into(),
            dependency: None,
            dependency_method: None,
            args_hash: None,
            agent_id: 5,
            interface: Some("echo".into()),
            by_reference: false,
        };
        let same = AssignInput {
            call_key: Some("k".into()),
            parent: Some("9".into()),
            action_hash: Some("h".into()),
            ..AssignInput::default()
        };
        assert!(check_it_is_the_same_call(&existing, &same).is_ok());
        let other = AssignInput {
            action_hash: Some("other".into()),
            ..same
        };
        assert_eq!(
            check_it_is_the_same_call(&existing, &other).unwrap_err().to_string(),
            "Nondeterministic workflow: call 'k' of task 9 was made to action 3 before, and names something else now."
        );
    }
}
