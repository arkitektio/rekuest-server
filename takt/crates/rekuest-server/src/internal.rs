//! The internal API: the Python server's GraphQL mutations, handed to takt.
//!
//! Every route is `POST {force_script_name}/internal/<op>` with a JSON body, and answers JSON.
//! Nothing here is public API: only the rekuest server beside takt may call it. It is served on
//! a listener of its own (`TAKT_INTERNAL_BIND`: a unix socket both mount, or an address), not on
//! the one agents and services reach.
//!
//! # Who may call
//!
//! Whoever can reach the listener, and that is the whole gate: a request that arrives here is
//! the server's. Nothing is signed and nothing is checked, so the listener must be one only the
//! server reaches: the unix socket the two mount, or an address nothing else is routed to.
//!
//! # The principal
//!
//! The GraphQL request's identity, which the backend reads (`CallerContext`), as primary keys:
//!
//! ```json
//! {"user": 1, "client": 2, "organization": 3, "roles": ["admin"]}
//! ```
//!
//! Ids may be numbers or numeric strings. `roles` are the membership's (`request.membership.roles`).
//!
//! # Routes
//!
//! | route | body | answer |
//! |---|---|---|
//! | `assign` | `{"principal", "input": AssignInput, "schedule"?, "signal"?, "trigger"?, "trigger_depth"?}` | `{"task", "reference", "created"}` |
//! | `resolve` | `{"principal", "input": {"implementation", "dependencies"?}}` (a dry run of an assign's dependency tree) | `{"dependencies", "meta", "satisfied"}` |
//! | `cancel`, `interrupt`, `pause` | `{"principal"?, "task"}` | `{"task"}` |
//! | `resume` | `{"principal"?, "task", "step"?}` | `{"task"}` |
//! | `decide` | `{"principal", "task", "approved", "answer"?, "values"?, "remember"?}` (a person answers a held task; see `facade::holds`) | `{"task"}` |
//! | `task/reschedule` | `{"principal", "task", "not_before", "duration_seconds"?}` (a scheduled task not yet dispatched; its caller or a coordinator; see `facade::scheduling`) | `{"task"}` |
//! | `task/reassign` | `{"principal", "task", "agent"?, "implementation"?}` (likewise, to another agent, checked as an assign) | `{"task"}` |
//! | `lock/break` | `{"principal", "lock", "confirmed"?}` (stop the task that has a lock, so it goes; `confirmed`: nothing moves any more; see `facade::locks`) | `{"task"}` |
//! | `task/take-over` | `{"principal", "task", "rest"?}` (a person does a held move themselves, or the dependency for the rest of the run; see `facade::takeover`) | `{"task"}` |
//! | `task/settle-move` | `{"principal", "task", "outcome"}` (where the thing of a move that failed halfway is: `THERE`, `AGAIN`, `GIVE_UP`; see `facade::halfway`) | `{"task"}` |
//! | `bounce`, `unblock` | `{"principal", "agent"}` | `{"agent"}` |
//! | `kick`, `block` | `{"principal", "agent", "reason"?}` (the reason goes to the agent in its Kick frame) | `{"agent"}` |
//! | `human/report` | `{"principal", "task", "report": {"kind": "START"} or {"kind": "COMPLETE", "returns"} or {"kind": "DECLINE", "reason"?}}` (a person on a task in their inbox; see `facade::human`) | `{"task"}` |
//! | `human/token` | `{"principal", "task", "presenter"}` (a task in the person's inbox; `presenter` the `client_id` they present it with) | `{"token"}` (null when none is minted) |
//! | `agent/cancel-tasks`, `agent/interrupt-tasks` | `{"principal", "agent"}` (every unfinished task of the agent; its owner or an admin only) | `{"tasks": [id, …]}` |
//! | `collect` | `{"principal", "drawers": [id, …]}` | `{"drawers"}` |
//! | `probe` | `{"principal", "input": ProbeInput}` | the probe's state, with `id` |
//! | `probe/cancel`, `probe/pause`, `probe/resume` | `{"principal", "probe"}` | the probe's state, with `id` |
//! | `agent/ensure` | `{"principal", "name"?, "description"?, "kind"?, "hook_url"?, "hook_url_secret"?, "clear_drawers"?, "granted_scopes"?}` (a present null clears) | `{"agent"}` |
//! | `agent/implement` | `{"principal", "input": ImplementAgentInput}` | `{"agent", "diagnostics"}` |
//! | `human/implement-dependency` | `{"principal", "dependency"}` (the principal's agent takes on what the dependency asks for: "Do it myself") | `{"agent", "implementations", "diagnostics"}` |
//! | `agent/add-implementations` | `{"principal", "implementations": [ImplementationInput, …]}` (upserts, reaps nothing: a person's agent) | `{"agent", "implementations", "diagnostics"}` |
//! | `agent/delete` | `{"principal", "agent"}` (kicks it, deletes it with everything below it) | `{"agent"}` |
//! | `implementation/delete` | `{"principal", "implementation"}` | `{"implementation"}` |
//! | `action/cleanup` | `{"principal", "actions"?: [id, …]}` (the organization's actions nothing implements) | `{"deleted"}` |
//! | `schedule/validate` | `{"interval_seconds"?, "cron"?, "timezone"}` | `{}`, or `400` saying what is wrong with the timing |
//! | `blok/parse` | `{"source"}` (a blok as BSX) | `{"components": [tree]}`, or `400` saying why it does not parse |
//! | `schedule/trigger` | `{"schedule"}` (run now) | `{"task"}` |
//! | `schedule/upcoming` | `{"timings": [{"interval_seconds"?, "cron"?, "timezone", "created_at", "count"}, …]}` (each timing's next slots after now) | `{"upcoming": [{"slots": [RFC 3339, …]} or {"error"}, …]}`, in the order asked |
//! | `trigger/fire` | `{"principal", "trigger", "signal"}` (a replay: fires the trigger on a stored signal, whatever its conditions) | `{"firing"}` |
//! | `drawer/shelve` | `{"principal", "identifier", "resource_id", "label"?, "description"?}` | `{"drawer"}` |
//! | `drawer/unshelve` | `{"principal", "id"}` (a resource id, else a drawer id) | `{"drawer"}` |
//! | `higher-order/create` | `{"principal", "input": {"lower", "interface", "definition", "config"?, "dependencies"?}}` | `{"implementation", "diagnostics"}` |
//!
//! `AssignInput` is `AssignInputModel`'s JSON (`action`, `action_hash`, `implementation`,
//! `agent` + `interface`, `dependency` + `method`, `args`, `reference`, `parent`, `parent_step`,
//! `call_key`, `hooks`, `capture`, `step`, `resolution`, `dependencies`, `not_before`). A
//! `dependencies` entry is `{"key", "mapped_agents": [{"key", "agent", "dependencies"?}],
//! "auto_resolve"?}`: a mapped agent's own `dependencies` overwrite one level down;
//! `ProbeInput` is `ProbeInputModel`'s (`action`, `action_hash`, `implementation`, `args`,
//! `reference`). Ids in answers are strings. A control without a principal is an internal,
//! trusted one (`caller=None`); with one, the task must be in the principal's organization.
//! Refused ops answer `400 {"error"}` (the Python `ValueError`) or `403 {"error"}` (its
//! `PermissionError`), with the Python server's messages.
//!
//! A changed schedule is not a route: the server says so with a `NOTIFY` in the transaction that
//! changes it ([`facade::schedule_notices`]).

use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use facade::backend::{self, AssignInput, AssignOrigin, BackendError};
use facade::caller_context::CallerContext;
use facade::probes::backend::{self as probe_backend, ProbeControl, ProbeInput};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::urls::Shared;

/// The internal routes, to be nested under the configuration's prefix.
pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/internal/assign", post(assign))
        .route("/internal/resolve", post(resolve))
        .route("/internal/cancel", post(cancel))
        .route("/internal/interrupt", post(interrupt))
        .route("/internal/pause", post(pause))
        .route("/internal/resume", post(resume))
        .route("/internal/decide", post(decide))
        .route("/internal/task/reschedule", post(reschedule))
        .route("/internal/task/reassign", post(reassign))
        .route("/internal/task/take-over", post(take_over))
        .route("/internal/task/settle-move", post(settle_move))
        .route("/internal/lock/break", post(break_lock))
        .route("/internal/human/report", post(human_report))
        .route("/internal/human/token", post(human_token))
        .route(
            "/internal/human/implement-dependency",
            post(implement_dependency),
        )
        .route("/internal/inquire", post(inquire))
        .route("/internal/bounce", post(bounce))
        .route("/internal/kick", post(kick))
        .route("/internal/block", post(block))
        .route("/internal/unblock", post(unblock))
        .route("/internal/agent/cancel-tasks", post(cancel_agent_tasks))
        .route(
            "/internal/agent/interrupt-tasks",
            post(interrupt_agent_tasks),
        )
        .route("/internal/collect", post(collect))
        .route("/internal/probe", post(probe))
        .route("/internal/probe/cancel", post(probe_cancel))
        .route("/internal/probe/pause", post(probe_pause))
        .route("/internal/probe/resume", post(probe_resume))
        .route("/internal/higher-order/create", post(create_higher_order))
        .route("/internal/agent/ensure", post(ensure_agent))
        .route("/internal/agent/implement", post(implement_agent))
        .route(
            "/internal/agent/add-implementations",
            post(add_implementations),
        )
        .route("/internal/agent/delete", post(delete_agent))
        .route("/internal/schedule/validate", post(validate_schedule))
        .route("/internal/blok/parse", post(parse_blok))
        .route("/internal/schedule/trigger", post(trigger_schedule))
        .route("/internal/schedule/upcoming", post(upcoming_slots))
        .route("/internal/trigger/fire", post(fire_trigger))
        .route(
            "/internal/implementation/delete",
            post(delete_implementation),
        )
        .route("/internal/action/cleanup", post(cleanup_actions))
        .route("/internal/drawer/shelve", post(shelve))
        .route("/internal/drawer/unshelve", post(unshelve))
}

/// A refusal, as JSON.
struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<BackendError> for Refusal {
    fn from(e: BackendError) -> Self {
        match e {
            BackendError::Refused(message) => Refusal(StatusCode::BAD_REQUEST, message),
            BackendError::Forbidden(message) => Refusal(StatusCode::FORBIDDEN, message),
            BackendError::Database(e) => {
                tracing::error!("internal API: {e}");
                Refusal(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
            }
        }
    }
}

impl From<facade::mutations::Refusal> for Refusal {
    fn from(e: facade::mutations::Refusal) -> Self {
        match e {
            facade::mutations::Refusal::Invalid(message) => {
                Refusal(StatusCode::BAD_REQUEST, message)
            }
            facade::mutations::Refusal::Db(e) => BackendError::Database(e).into(),
        }
    }
}

type Answer = Result<Json<Value>, Refusal>;

/// An id as a number or a numeric string.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Id {
    Number(i64),
    Text(String),
}

impl Id {
    fn get(&self) -> Result<i64, Refusal> {
        match self {
            Id::Number(id) => Ok(*id),
            Id::Text(id) => backend::parse_id(id).map_err(Refusal::from),
        }
    }

    fn text(&self) -> String {
        match self {
            Id::Number(id) => id.to_string(),
            Id::Text(id) => id.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Principal {
    user: Option<Id>,
    client: Option<Id>,
    organization: Option<Id>,
    #[serde(default)]
    roles: Vec<String>,
}

impl Principal {
    fn organization(&self) -> Result<i64, Refusal> {
        match &self.organization {
            Some(organization) => organization.get(),
            None => Err(Refusal(
                StatusCode::BAD_REQUEST,
                "The principal has no organization".into(),
            )),
        }
    }

    /// `(client, user, organization)`: whose agent an agent route acts on.
    fn identity(&self) -> Result<(i64, i64, i64), Refusal> {
        let (Some(user), Some(client)) = (&self.user, &self.client) else {
            return Err(Refusal(
                StatusCode::BAD_REQUEST,
                "The principal needs a user and a client".into(),
            ));
        };
        Ok((client.get()?, user.get()?, self.organization()?))
    }

    async fn context(&self, state: &Shared) -> Result<CallerContext, Refusal> {
        let (Some(user), Some(client)) = (&self.user, &self.client) else {
            return Err(Refusal(
                StatusCode::BAD_REQUEST,
                "The principal needs a user and a client".into(),
            ));
        };
        let organization = self.organization.as_ref().map(Id::get).transpose()?;
        CallerContext::load(
            &state.facade.db,
            user.get()?,
            client.get()?,
            organization,
            self.roles.clone(),
        )
        .await
        .map_err(|e| match e {
            sqlx::Error::RowNotFound => Refusal(
                StatusCode::BAD_REQUEST,
                "The principal names no known user and client".into(),
            ),
            e => BackendError::Database(e).into(),
        })
    }
}

/// The request, read from its body.
fn parse<T: for<'de> Deserialize<'de>>(body: &Bytes) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|e| Refusal(StatusCode::BAD_REQUEST, e.to_string()))
}

/// The handler signature every route shares.
macro_rules! internal {
    ($name:ident, $body:ty, |$state:ident, $request:ident| $run:expr) => {
        async fn $name(State($state): State<Shared>, body: Bytes) -> Answer {
            let $request: $body = parse(&body)?;
            $run
        }
    };
}

#[derive(Debug, Deserialize)]
struct AssignRequest {
    principal: Principal,
    input: AssignInput,
    #[serde(default)]
    schedule: Option<Id>,
    #[serde(default)]
    signal: Option<Id>,
    #[serde(default)]
    trigger: Option<Id>,
    #[serde(default)]
    trigger_depth: i16,
}

internal!(assign, AssignRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let origin = AssignOrigin {
        schedule: request.schedule.as_ref().map(Id::get).transpose()?,
        signal: request.signal.as_ref().map(Id::get).transpose()?,
        trigger: request.trigger.as_ref().map(Id::get).transpose()?,
        trigger_depth: request.trigger_depth,
    };
    let assigned =
        backend::assign_with_status(&state.facade, &principal, &request.input, origin).await?;
    Ok(Json(json!({
        "task": assigned.task.to_string(),
        "reference": assigned.reference,
        "created": assigned.created,
    })))
});

#[derive(Debug, Deserialize)]
struct ResolveInput {
    implementation: Id,
    #[serde(default)]
    dependencies: Vec<backend::ResolvedDependencyInput>,
}

#[derive(Debug, Deserialize)]
struct ResolveRequest {
    principal: Principal,
    input: ResolveInput,
}

internal!(resolve, ResolveRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let tree = backend::resolve_dependencies(
        &state.facade,
        &principal,
        &request.input.implementation.text(),
        &request.input.dependencies,
    )
    .await?;
    Ok(Json(tree))
});

#[derive(Debug, Deserialize)]
struct ControlRequest {
    #[serde(default)]
    principal: Option<Principal>,
    task: Id,
    #[serde(default)]
    step: bool,
}

/// The caller of a control: the principal's (`get_caller_for_context`), or none (trusted).
async fn control(state: &Shared, request: &ControlRequest, control: backend::Control) -> Answer {
    let caller = match &request.principal {
        Some(principal) => {
            let principal = principal.context(state).await?;
            Some(backend::get_caller_for_context(&state.facade.db, &principal).await?)
        }
        None => None,
    };
    let task =
        backend::request_control(&state.facade, &request.task.text(), control, caller).await?;
    Ok(Json(json!({"task": task.to_string()})))
}

#[derive(Debug, Deserialize)]
struct InquireRequest {
    #[serde(default)]
    principal: Option<Principal>,
    task: Id,
}

// Ask a task's agent whether it is still on it (`facade::inquiry`). Whoever assigned the
// task may ask; a trusted caller (no principal) may ask about any.
internal!(inquire, InquireRequest, |state, request| {
    let task = request.task.text();
    if let Some(principal) = &request.principal {
        let principal = principal.context(&state).await?;
        let caller = backend::get_caller_for_context(&state.facade.db, &principal).await?;
        if facade::inquiry::caller_of(&state.facade, &task).await? != Some(caller) {
            return Err(BackendError::Forbidden("Not a task you assigned.".into()).into());
        }
    }
    let inquiry = facade::inquiry::inquire(&state.facade, &task).await?;
    Ok(Json(json!(inquiry)))
});

internal!(cancel, ControlRequest, |state, request| control(
    &state,
    &request,
    backend::Control::Cancel
)
.await);
internal!(interrupt, ControlRequest, |state, request| control(
    &state,
    &request,
    backend::Control::Interrupt
)
.await);
internal!(pause, ControlRequest, |state, request| control(
    &state,
    &request,
    backend::Control::Pause
)
.await);
internal!(resume, ControlRequest, |state, request| {
    let step = request.step;
    control(&state, &request, backend::Control::Resume { step }).await
});

#[derive(Debug, Deserialize)]
struct RescheduleRequest {
    principal: Principal,
    task: Id,
    not_before: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    duration_seconds: Option<i64>,
}

internal!(reschedule, RescheduleRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let task = facade::scheduling::reschedule(
        &state.facade,
        &principal,
        &request.task.text(),
        request.not_before,
        request.duration_seconds,
    )
    .await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct ReassignRequest {
    principal: Principal,
    task: Id,
    #[serde(default)]
    agent: Option<Id>,
    #[serde(default)]
    implementation: Option<Id>,
}

internal!(reassign, ReassignRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let task = facade::scheduling::reassign(
        &state.facade,
        &principal,
        &request.task.text(),
        request.agent.as_ref().map(Id::text).as_deref(),
        request.implementation.as_ref().map(Id::text).as_deref(),
    )
    .await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct DecideRequest {
    principal: Principal,
    task: Id,
    approved: bool,
    #[serde(default)]
    answer: Option<String>,
    /// The answer through the hold's blok, checked against its returns.
    #[serde(default)]
    values: Option<serde_json::Map<String, serde_json::Value>>,
    /// Keep the approval as an allowance: `RUN`, `ASKER` or `ALWAYS`.
    #[serde(default)]
    remember: Option<String>,
}

internal!(decide, DecideRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let task = facade::holds::decide_remembering(
        &state.facade,
        &principal,
        &request.task.text(),
        request.approved,
        request.answer.clone(),
        request.values.clone(),
        facade::holds::Remember::parse(request.remember.as_deref())?,
    )
    .await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct AgentRequest {
    principal: Principal,
    agent: Id,
    #[serde(default)]
    reason: Option<String>,
}

/// Cancel or interrupt all of an agent's tasks.
#[derive(Debug, Deserialize)]
struct HumanReportRequest {
    principal: Principal,
    task: Id,
    report: facade::human::HumanReport,
}

internal!(human_report, HumanReportRequest, |state, request| {
    let (_, user, organization) = request.principal.identity()?;
    let task = request.task.get()?;
    facade::human::report(&state.facade, user, organization, task, &request.report).await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct TakeOverRequest {
    principal: Principal,
    task: Id,
    #[serde(default)]
    rest: bool,
}

internal!(take_over, TakeOverRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let task =
        facade::takeover::take_over(&state.facade, &principal, request.task.get()?, request.rest)
            .await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct SettleMoveRequest {
    principal: Principal,
    task: Id,
    outcome: String,
}

internal!(settle_move, SettleMoveRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let outcome = facade::halfway::Outcome::parse(&request.outcome)?;
    let task =
        facade::halfway::settle(&state.facade, &principal, request.task.get()?, outcome).await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct BreakLockRequest {
    principal: Principal,
    lock: Id,
    #[serde(default)]
    confirmed: bool,
}

internal!(break_lock, BreakLockRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let task = facade::locks::break_lock(
        &state.facade,
        &principal,
        request.lock.get()?,
        request.confirmed,
    )
    .await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct HumanTokenRequest {
    principal: Principal,
    task: Id,
    presenter: String,
}

internal!(human_token, HumanTokenRequest, |state, request| {
    let (_, user, organization) = request.principal.identity()?;
    let task = request.task.get()?;
    let token =
        facade::human::token(&state.facade, user, organization, task, &request.presenter).await?;
    Ok(Json(json!({"token": token})))
});

#[derive(Debug, Deserialize)]
struct ImplementDependencyRequest {
    principal: Principal,
    dependency: Id,
}

internal!(
    implement_dependency,
    ImplementDependencyRequest,
    |state, request| {
        let (client, user, organization) = request.principal.identity()?;
        let implementations = facade::human::dependency_implementations(
            &state.facade,
            organization,
            request.dependency.get()?,
        )
        .await?;
        let (agent, ids, diagnostics) = facade::mutations::agent::add_implementations(
            &state.facade,
            client,
            user,
            organization,
            &implementations,
        )
        .await?;
        Ok(Json(json!({
            "agent": agent.to_string(),
            "implementations": ids.iter().map(i64::to_string).collect::<Vec<_>>(),
            "diagnostics": diagnostics,
        })))
    }
);

async fn agent_tasks(state: &Shared, request: &AgentRequest, control: backend::Control) -> Answer {
    let principal = request.principal.context(state).await?;
    let tasks =
        backend::control_agent_tasks(&state.facade, &principal, &request.agent.text(), control)
            .await?;
    let tasks: Vec<String> = tasks.iter().map(i64::to_string).collect();
    Ok(Json(json!({"tasks": tasks})))
}

internal!(cancel_agent_tasks, AgentRequest, |state, request| {
    agent_tasks(&state, &request, backend::Control::Cancel).await
});
internal!(interrupt_agent_tasks, AgentRequest, |state, request| {
    agent_tasks(&state, &request, backend::Control::Interrupt).await
});

internal!(bounce, AgentRequest, |state, request| {
    let organization = request.principal.organization()?;
    let agent = backend::bounce(&state.facade, organization, &request.agent.text()).await?;
    Ok(Json(json!({"agent": agent.to_string()})))
});
internal!(kick, AgentRequest, |state, request| {
    let organization = request.principal.organization()?;
    let agent = backend::kick(
        &state.facade,
        organization,
        &request.agent.text(),
        request.reason.clone(),
    )
    .await?;
    Ok(Json(json!({"agent": agent.to_string()})))
});
internal!(block, AgentRequest, |state, request| {
    let organization = request.principal.organization()?;
    let agent = backend::block(
        &state.facade,
        organization,
        &request.agent.text(),
        request.reason.clone(),
    )
    .await?;
    Ok(Json(json!({"agent": agent.to_string()})))
});
internal!(unblock, AgentRequest, |state, request| {
    let organization = request.principal.organization()?;
    let agent = backend::unblock(&state.facade, organization, &request.agent.text()).await?;
    Ok(Json(json!({"agent": agent.to_string()})))
});

internal!(delete_agent, AgentRequest, |state, request| {
    let organization = request.principal.organization()?;
    let agent =
        facade::removal::delete_agent(&state.facade, organization, &request.agent.text()).await?;
    Ok(Json(json!({"agent": agent.to_string()})))
});

#[derive(Debug, Deserialize)]
struct ImplementationRequest {
    principal: Principal,
    implementation: Id,
}

internal!(
    delete_implementation,
    ImplementationRequest,
    |state, request| {
        let organization = request.principal.organization()?;
        let implementation = facade::removal::delete_implementation(
            &state.facade,
            organization,
            &request.implementation.text(),
        )
        .await?;
        Ok(Json(json!({"implementation": implementation.to_string()})))
    }
);

#[derive(Debug, Deserialize)]
struct CleanupRequest {
    principal: Principal,
    #[serde(default)]
    actions: Option<Vec<Id>>,
}

internal!(cleanup_actions, CleanupRequest, |state, request| {
    let organization = request.principal.organization()?;
    let actions = request
        .actions
        .as_ref()
        .map(|actions| actions.iter().map(Id::get).collect::<Result<Vec<_>, _>>())
        .transpose()?;
    let deleted =
        facade::removal::cleanup_actions(&state.facade, organization, actions.as_deref()).await?;
    Ok(Json(json!({"deleted": deleted})))
});

#[derive(Debug, Deserialize)]
struct TimingRequest {
    #[serde(default)]
    interval_seconds: Option<i64>,
    #[serde(default)]
    cron: Option<String>,
    timezone: String,
}

internal!(validate_schedule, TimingRequest, |_state, request| {
    facade::timing::Timing {
        interval_seconds: request.interval_seconds,
        cron: request.cron.clone(),
        timezone: request.timezone.clone(),
    }
    .validate()
    .map_err(|message| Refusal(StatusCode::BAD_REQUEST, message))?;
    Ok(Json(json!({})))
});

#[derive(Debug, Deserialize)]
struct ParseBlokRequest {
    source: String,
}

internal!(parse_blok, ParseBlokRequest, |_state, request| {
    let tree = rekuest_core::bsx::parse_bsx_default(&request.source)
        .map_err(|error| Refusal(StatusCode::BAD_REQUEST, error.to_string()))?;
    Ok(Json(json!({"components": [tree]})))
});

#[derive(Debug, Deserialize)]
struct ScheduleRequest {
    schedule: Id,
}

internal!(trigger_schedule, ScheduleRequest, |state, request| {
    let task = facade::schedules::trigger(&state.facade, request.schedule.get()?).await?;
    Ok(Json(json!({"task": task.to_string()})))
});

#[derive(Debug, Deserialize)]
struct UpcomingTiming {
    #[serde(default)]
    interval_seconds: Option<i64>,
    #[serde(default)]
    cron: Option<String>,
    timezone: String,
    created_at: chrono::DateTime<chrono::Utc>,
    count: usize,
}

#[derive(Debug, Deserialize)]
struct UpcomingRequest {
    timings: Vec<UpcomingTiming>,
}

// One request for every schedule a query lists. A timing takt cannot read fails alone: its
// neighbours still get their slots.
internal!(upcoming_slots, UpcomingRequest, |_state, request| {
    let upcoming: Vec<Value> = request
        .timings
        .iter()
        .map(|asked| {
            let timing = facade::timing::Timing {
                interval_seconds: asked.interval_seconds,
                cron: asked.cron.clone(),
                timezone: asked.timezone.clone(),
            };
            let slots = timing.validate().and_then(|()| {
                facade::schedules::upcoming(&timing, asked.created_at, asked.count.min(50))
            });
            match slots {
                Ok(slots) => {
                    let slots: Vec<String> =
                        slots.iter().map(chrono::DateTime::to_rfc3339).collect();
                    json!({"slots": slots})
                }
                Err(message) => json!({"error": message}),
            }
        })
        .collect();
    Ok(Json(json!({"upcoming": upcoming})))
});

#[derive(Debug, Deserialize)]
struct FireRequest {
    principal: Principal,
    trigger: Id,
    signal: Id,
}

internal!(fire_trigger, FireRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let Some(organization) = principal.organization else {
        return Err(Refusal(
            StatusCode::BAD_REQUEST,
            "Cannot fire a trigger without an organization".into(),
        ));
    };
    let firing = facade::triggers::replay(
        &state.facade,
        organization,
        request.trigger.get()?,
        request.signal.get()?,
    )
    .await?;
    Ok(Json(json!({"firing": firing.to_string()})))
});

#[derive(Debug, Deserialize)]
struct CollectRequest {
    principal: Principal,
    drawers: Vec<Id>,
}

internal!(collect, CollectRequest, |state, request| {
    let organization = request.principal.organization()?;
    let drawers: Vec<String> = request.drawers.iter().map(Id::text).collect();
    let drawers = backend::collect(&state.facade, organization, &drawers).await?;
    Ok(Json(json!({"drawers": drawers})))
});

#[derive(Debug, Deserialize)]
struct ProbeRequest {
    principal: Principal,
    input: ProbeInput,
}

internal!(probe, ProbeRequest, |state, request| {
    let principal = request.principal.context(&state).await?;
    let probe = probe_backend::probe(&state.facade, &principal, &request.input, "graphql").await?;
    Ok(Json(json!(probe)))
});

#[derive(Debug, Deserialize)]
struct ProbeControlRequest {
    principal: Principal,
    probe: String,
}

async fn probe_control(state: &Shared, request: &ProbeControlRequest, op: ProbeControl) -> Answer {
    let principal = request.principal.context(state).await?;
    let probe = probe_backend::control(&state.facade, &principal, &request.probe, op).await?;
    Ok(Json(json!(probe)))
}

internal!(probe_cancel, ProbeControlRequest, |state, request| {
    probe_control(&state, &request, ProbeControl::Cancel).await
});
internal!(probe_pause, ProbeControlRequest, |state, request| {
    probe_control(&state, &request, ProbeControl::Pause).await
});
internal!(probe_resume, ProbeControlRequest, |state, request| {
    probe_control(&state, &request, ProbeControl::Resume).await
});

#[derive(Debug, Deserialize)]
struct CreateHigherOrderRequest {
    principal: Principal,
    input: facade::mutations::higher_order::CreateHigherOrderInput,
}

internal!(
    create_higher_order,
    CreateHigherOrderRequest,
    |state, request| {
        let organization = request.principal.organization()?;
        let created = facade::mutations::higher_order::create_higher_order_implementation(
            &state.facade,
            organization,
            request.input,
        )
        .await?;
        Ok(Json(json!({
            "implementation": created.implementation.to_string(),
            "diagnostics": created.diagnostics,
        })))
    }
);

#[derive(Debug, Deserialize)]
struct EnsureAgentRequest {
    principal: Principal,
    /// The scopes of the token that ensures the agent: what its calls and bloks may do. A
    /// HookAgent never registers over the socket, so this is the only place they come from.
    #[serde(default)]
    granted_scopes: Option<Vec<String>>,
    #[serde(flatten)]
    input: facade::mutations::agent::EnsureAgentInput,
}

internal!(ensure_agent, EnsureAgentRequest, |state, request| {
    let (client, user, organization) = request.principal.identity()?;
    let agent =
        facade::mutations::agent::ensure(&state.facade, client, user, organization, &request.input)
            .await?;
    if let Some(scopes) = &request.granted_scopes {
        let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
        facade::registration::set_granted_scopes(&state.facade.db, agent, &scopes)
            .await
            .map_err(BackendError::Database)?;
    }
    Ok(Json(json!({"agent": agent.to_string()})))
});

#[derive(Debug, Deserialize)]
struct ImplementAgentRequest {
    principal: Principal,
    input: rekuest_core::inputs::ImplementAgentInputModel,
}

internal!(implement_agent, ImplementAgentRequest, |state, request| {
    let (client, user, organization) = request.principal.identity()?;
    let mut input = request.input;
    input
        .validate()
        .map_err(|e| Refusal(StatusCode::BAD_REQUEST, e.0))?;
    let (agent, diagnostics) =
        facade::mutations::agent::implement(&state.facade, client, user, organization, &input)
            .await?;
    Ok(Json(
        json!({"agent": agent.to_string(), "diagnostics": diagnostics}),
    ))
});

#[derive(Debug, Deserialize)]
struct AddImplementationsRequest {
    principal: Principal,
    implementations: Vec<rekuest_core::inputs::ImplementationInputModel>,
}

internal!(
    add_implementations,
    AddImplementationsRequest,
    |state, request| {
        let (client, user, organization) = request.principal.identity()?;
        let (agent, ids, diagnostics) = facade::mutations::agent::add_implementations(
            &state.facade,
            client,
            user,
            organization,
            &request.implementations,
        )
        .await?;
        Ok(Json(json!({
            "agent": agent.to_string(),
            "implementations": ids.iter().map(i64::to_string).collect::<Vec<_>>(),
            "diagnostics": diagnostics,
        })))
    }
);

#[derive(Debug, Deserialize)]
struct ShelveRequest {
    principal: Principal,
    identifier: String,
    resource_id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

internal!(shelve, ShelveRequest, |state, request| {
    let (client, user, organization) = request.principal.identity()?;
    let db = &state.facade.db;
    let agent = facade::registration::ensure_agent(db, client, user, organization)
        .await
        .map_err(BackendError::Database)?;
    let drawer = facade::registration::shelve(
        db,
        agent,
        &request.identifier,
        &request.resource_id,
        request.label.as_deref(),
        request.description.as_deref(),
        facade::registration::ShelvedBy::Api,
    )
    .await
    .map_err(BackendError::Database)?;
    Ok(Json(json!({"drawer": drawer.to_string()})))
});

#[derive(Debug, Deserialize)]
struct UnshelveRequest {
    principal: Principal,
    id: String,
}

internal!(unshelve, UnshelveRequest, |state, request| {
    let (client, user, organization) = request.principal.identity()?;
    let db = &state.facade.db;
    let agent = facade::registration::ensure_agent(db, client, user, organization)
        .await
        .map_err(BackendError::Database)?;
    facade::registration::unshelve(db, agent, &request.id)
        .await
        .map_err(|e| match e {
            facade::registration::UnshelveError::Database(e) => {
                Refusal::from(BackendError::Database(e))
            }
            refused => Refusal(StatusCode::BAD_REQUEST, refused.to_string()),
        })?;
    Ok(Json(json!({"drawer": request.id})))
});
