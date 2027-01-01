//! The change fan-out (`facade/signals.py`, and `facade/transport.py`'s `publish_task_event`).
//!
//! Django fires these from `post_save`/`post_delete` and broadcasts on commit. takt writes
//! with SQL, so it calls them itself, after the writing transaction committed. Each loads what
//! it needs, builds the payload the Python side builds (`facade::channel_events`) and sends it
//! on the same channel to the same groups, where the GraphQL subscriptions and the agent
//! sockets pick it up. A failed broadcast is logged, never returned: the write it reports on
//! already happened.
//!
//! Not ported here: the webhook caller mirror of `publish_task_event`
//! (`_deliver_caller_event_to_webhook`, an HTTP POST to a HookAgent caller), which comes with
//! the hook agents.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::channel_events::{
    ChildTaskEvent, CrudEvent, PatchEvent, RuleFeedEvent, SignalFeedEvent, StateUpdateEvent,
    TaskChangePayload, TaskEventCreatedEvent, TaskEventPayload,
};
use crate::channels;
use crate::context::Context;

async fn publish(ctx: &Context, channel: &str, payload: &impl Serialize, groups: Vec<String>) {
    if let Err(e) = kante::channel::broadcast(&ctx.channel_layer, channel, payload, &groups).await {
        tracing::error!(channel, ?groups, "broadcast failed: {e}");
    }
}

/// A signal arrived (`created`) or was matched against the triggers: tell its organization's
/// `signals` subscribers. Ids only; they fetch the row.
pub async fn signal_changed(ctx: &Context, signal: i64, organization: i64, created: bool) {
    let event = SignalFeedEvent {
        create: created.then_some(signal),
        update: (!created).then_some(signal),
    };
    publish(
        ctx,
        channels::SIGNAL_FEED,
        &event,
        vec![format!("signals_org_{organization}")],
    )
    .await;
}

/// The rule whose bookkeeping takt just wrote.
#[derive(Debug, Clone, Copy)]
pub enum Rule {
    Schedule(i64),
    Trigger(i64),
}

/// takt wrote a rule's bookkeeping (counts, failures, the last error): tell its organization's
/// `schedules` / `triggers` subscribers. The Python server reports its own writes (a user's edit).
pub async fn rule_changed(ctx: &Context, rule: Rule, organization: i64) {
    let event = match rule {
        Rule::Schedule(id) => RuleFeedEvent {
            schedule: Some(id),
            trigger: None,
            change: "update",
        },
        Rule::Trigger(id) => RuleFeedEvent {
            schedule: None,
            trigger: Some(id),
            change: "update",
        },
    };
    publish(
        ctx,
        channels::RULE_FEED,
        &event,
        vec![format!("rules_org_{organization}")],
    )
    .await;
}

/// A task as its change feeds read it.
#[derive(sqlx::FromRow)]
pub(crate) struct TaskRow {
    pub id: i64,
    pub reference: String,
    pub is_done: bool,
    pub latest_event_kind: String,
    pub latest_instruct_kind: String,
    pub action_id: i64,
    pub implementation_id: Option<i64>,
    pub agent_id: i64,
    pub root_id: Option<i64>,
    pub parent_id: Option<i64>,
    pub caller_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub revision: i64,
}

impl TaskRow {
    /// `TaskChangePayload.from_task`.
    fn payload(&self) -> TaskChangePayload {
        TaskChangePayload {
            id: self.id.to_string(),
            reference: Some(self.reference.clone()),
            is_done: self.is_done,
            latest_event_kind: self.latest_event_kind.clone(),
            latest_instruct_kind: self.latest_instruct_kind.clone(),
            action: self.action_id.to_string(),
            implementation: self.implementation_id.map(|id| id.to_string()),
            agent: Some(self.agent_id.to_string()),
            root: self.root_id.map(|id| id.to_string()),
            parent: self.parent_id.map(|id| id.to_string()),
            created_at: self.created_at,
            updated_at: self.updated_at,
            finished_at: self.finished_at,
            revision: self.revision,
        }
    }
}

async fn caller_organization(ctx: &Context, caller: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT organization_id FROM facade_caller WHERE id = $1")
        .bind(caller)
        .fetch_one(&ctx.db)
        .await
}

/// The group of one implementation's task feed: its tasks as they start and end, and what
/// they report. Per implementation, not per agent: a subscriber's process shares one bounded
/// receive queue, and a chatty sibling action must not push out the watched one's last event.
pub fn implementation_task_events(implementation: i64) -> String {
    format!("implementation_task_events_{implementation}")
}

/// The group of one task's own event feed (`taskEvents(task:)`): every event the task records,
/// logs included, whoever called it. Python listens on the same name
/// (`facade/channels.py::task_events`).
pub fn task_events(task: i64) -> String {
    format!("task_events_{task}")
}

/// The group of one live inform (`blok:<id>` of a caller session).
pub fn live_blok(materialized: i64) -> String {
    format!("live_blok_{materialized}")
}

/// A live inform changed: whoever follows it is sent it whole.
pub async fn live_blok_changed(ctx: &Context, materialized: i64) {
    match crate::task_bloks::live_blok(&ctx.db, materialized).await {
        Ok(Some(blok)) => {
            publish(
                ctx,
                channels::LIVE_BLOK,
                &blok,
                vec![live_blok(materialized)],
            )
            .await
        }
        Ok(None) => {}
        Err(e) => tracing::error!(materialized, "live blok fan-out failed: {e}"),
    }
}

/// The event kinds a task's record is made of (progress, results, the end): what the
/// implementation's feed carries. Logs and lifecycle chatter change nothing a viewer shows.
fn is_reported(kind: &str) -> bool {
    kind == "PROGRESS" || kind == "YIELD" || crate::persist::transitions::is_terminal(kind)
}

/// A task was saved (`task_post_save`): a new root task reaches its caller's and its
/// organization's feeds; every task reaches its agent's feed; a child reaches its parent's and
/// its root's; a task that started or ended reaches its implementation's feed.
pub async fn task_saved(ctx: &Context, task_id: i64, created: bool) {
    if let Err(e) = task_saved_inner(ctx, task_id, created).await {
        tracing::error!(task_id, "task fan-out failed: {e}");
    }
}

async fn task_saved_inner(ctx: &Context, task_id: i64, created: bool) -> Result<(), sqlx::Error> {
    let task: TaskRow = sqlx::query_as(
        "SELECT id, reference, is_done, latest_event_kind, latest_instruct_kind,
                action_id, implementation_id, agent_id, root_id, parent_id, caller_id,
                created_at, updated_at, finished_at, revision
           FROM facade_task WHERE id = $1",
    )
    .bind(task_id)
    .fetch_one(&ctx.db)
    .await?;
    let organization = match task.caller_id.filter(|_| created && task.root_id.is_none()) {
        Some(caller) => Some(caller_organization(ctx, caller).await?),
        None => None,
    };
    fan_out(ctx, &task, created, organization).await;
    Ok(())
}

/// [`task_saved`] for a task just created, from the row as it was written: nothing is read back.
pub(crate) async fn task_created(ctx: &Context, task: TaskRow, organization: i64) {
    fan_out(ctx, &task, true, Some(organization)).await;
}

/// Tell the feeds of a saved task, all at once: each group is told one thing here, so there is
/// no order among them to keep. `organization` is its caller's (read of a new root only).
async fn fan_out(ctx: &Context, task: &TaskRow, created: bool, organization: Option<i64>) {
    let payload = task.payload();
    let create = TaskEventCreatedEvent {
        event: None,
        create: Some(payload.clone()),
    };
    let change = if created {
        ChildTaskEvent {
            create: Some(payload),
            update: None,
        }
    } else {
        ChildTaskEvent {
            create: None,
            update: Some(payload),
        }
    };

    let roots = match (task.caller_id, organization) {
        (Some(caller), Some(organization)) if created && task.root_id.is_none() => vec![
            format!("root_tasks_caller_{caller}"),
            format!("root_tasks_org_{organization}"),
        ],
        _ => vec![],
    };
    // The latest task of an implementation changes when one starts, and its end is said here
    // as well as by its terminal event: two messages, so one lost leaves no task running forever.
    let implementation = task
        .implementation_id
        .filter(|_| created || task.is_done)
        .map(implementation_task_events);
    let mut above = vec![];
    if let Some(parent) = task.parent_id {
        above.push(format!("child_tasks_{parent}"));
        if let Some(root) = task.root_id.filter(|root| *root != parent) {
            above.push(format!("child_tasks_{root}"));
        }
    }
    let agent = vec![format!("agent_tasks_{}", task.agent_id)];
    tokio::join!(
        publish(ctx, channels::TASK_EVENT, &create, roots),
        publish(
            ctx,
            channels::TASK_EVENT,
            &create,
            implementation.into_iter().collect()
        ),
        publish(ctx, channels::AGENT_TASK, &change, agent),
        publish(ctx, channels::CHILD_TASK, &change, above),
    );
}

#[derive(sqlx::FromRow)]
struct EventRow {
    id: i64,
    task_id: i64,
    kind: String,
    message: Option<String>,
    progress: Option<i32>,
    returns: Option<Value>,
    level: Option<String>,
    value: Option<Value>,
    created_at: DateTime<Utc>,
    task_seq: Option<i64>,
    caller_id: Option<i64>,
    root_id: Option<i64>,
    implementation_id: Option<i64>,
    calling_agent: Option<i64>,
    calling_agent_connected: Option<bool>,
}

/// The agent whose running task asked for a child, as the child's events find it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallingAgent {
    pub id: i64,
    pub connected: bool,
}

/// Where a persisted task event goes: the task's caller and root, and its implementation.
pub struct EventRouting {
    pub caller: Option<i64>,
    pub root: Option<i64>,
    pub implementation: Option<i64>,
    /// For a child: the socket agent that runs its parent and is its caller, while the parent
    /// still runs. Its events go to that agent's own queue instead of the caller group.
    pub calling_agent: Option<CallingAgent>,
}

/// The payload of a persisted task event (`TaskEventPayload.from_event`).
pub async fn task_event_payload(
    ctx: &Context,
    event_id: i64,
) -> Result<(TaskEventPayload, EventRouting), sqlx::Error> {
    let event: EventRow = sqlx::query_as(
        "SELECT e.id, e.task_id, e.kind, e.message, e.progress, e.returns, e.level, e.value, e.created_at,
                e.task_seq, t.caller_id, t.root_id, t.implementation_id,
                pa.id AS calling_agent, pa.connected AS calling_agent_connected
           FROM facade_taskevent e JOIN facade_task t ON t.id = e.task_id
           LEFT JOIN facade_task p ON p.id = t.parent_id AND p.is_done = false
           LEFT JOIN facade_caller c ON c.id = t.caller_id
           LEFT JOIN facade_agent pa ON pa.id = p.agent_id AND pa.kind NOT IN ('WEBHOOK', 'HUMAN', 'THING')
                AND pa.client_id = c.client_id AND pa.user_id = c.user_id
                AND pa.organization_id = c.organization_id
          WHERE e.id = $1",
    )
    .bind(event_id)
    .fetch_one(&ctx.db)
    .await?;
    Ok((
        TaskEventPayload {
            id: event.id.to_string(),
            task: event.task_id.to_string(),
            kind: event.kind,
            message: event.message,
            progress: event.progress.map(i64::from),
            returns: event.returns,
            level: event.level.filter(|level| !level.is_empty()),
            value: event.value,
            created_at: event.created_at,
            task_seq: event.task_seq,
        },
        EventRouting {
            caller: event.caller_id,
            root: event.root_id,
            implementation: event.implementation_id,
            calling_agent: event.calling_agent.map(|id| CallingAgent {
                id,
                connected: event.calling_agent_connected.unwrap_or(false),
            }),
        },
    ))
}

/// What a caller cannot do without: everything but the chatter of a running task. It is kept
/// for an agent that is away; progress and logs are only worth sending to one that listens.
fn is_kept_for_its_caller(kind: &str) -> bool {
    kind != "PROGRESS" && kind != "LOG"
}

/// A child's event reaches the agent that asked for it through that agent's own commands: kept
/// while the agent is away, delivered in order, acknowledged (`consumers/agent_queue.rs`). The
/// row was written with the event (`persist::transitions::insert_event`); a `PROGRESS` that
/// passed the gate is written here. What is left to do is wake the agent's connection.
/// Whether the event went that way; if not, it goes the caller group's.
async fn queue_for_calling_agent(
    ctx: &Context,
    agent: CallingAgent,
    payload: &TaskEventPayload,
) -> bool {
    if !agent.connected && !is_kept_for_its_caller(&payload.kind) {
        return false;
    }
    if payload.kind == "PROGRESS" {
        let (Ok(task), Ok(event)) = (payload.task.parse::<i64>(), payload.id.parse::<i64>()) else {
            return false;
        };
        if let Err(e) =
            crate::consumers::agent_queue::push_event(&ctx.db, agent.id, task, event).await
        {
            tracing::error!(agent = agent.id, event = %payload.id, "keeping a child's progress for its caller failed: {e}");
            return false;
        }
    }
    crate::consumers::agent_queue::wake(ctx, agent.id).await;
    true
}

/// A task event was recorded (`task_event_post_save` → `publish_task_event`): it reaches its
/// task's caller (a child's reach the agent that asked for it through that agent's own queue;
/// anything else goes to `task_caller_{caller}`, which the caller's sockets joined), and, for a
/// root task, the caller's and the organization's root-task feeds. What a task's record is made
/// of also reaches its implementation's feed, whoever called it and even if nobody did, and
/// every event reaches the task's own feed (`task_events_{task}`).
pub async fn task_event_created(ctx: &Context, event_id: i64) {
    if let Err(e) = task_event_created_inner(ctx, event_id).await {
        tracing::error!(event_id, "task event fan-out failed: {e}");
    }
}

async fn task_event_created_inner(ctx: &Context, event_id: i64) -> Result<(), sqlx::Error> {
    let (payload, routing) = task_event_payload(ctx, event_id).await?;
    // A progress held back by the gate goes out before whatever followed it.
    if payload.kind != "PROGRESS" {
        if let Some(held) = payload
            .task
            .parse()
            .ok()
            .and_then(crate::progress_gate::take_held)
        {
            Box::pin(task_event_created_inner(ctx, held)).await?;
        }
    }
    if let Some(implementation) = routing
        .implementation
        .filter(|_| is_reported(&payload.kind))
    {
        publish(
            ctx,
            channels::TASK_EVENT,
            &TaskEventCreatedEvent {
                event: Some(payload.clone()),
                create: None,
            },
            vec![implementation_task_events(implementation)],
        )
        .await;
    }
    if let Ok(task) = payload.task.parse::<i64>() {
        publish(
            ctx,
            channels::TASK_EVENT,
            &TaskEventCreatedEvent {
                event: Some(payload.clone()),
                create: None,
            },
            vec![task_events(task)],
        )
        .await;
    }
    let root = routing.root;
    let Some(caller) = routing.caller else {
        return Ok(());
    };
    tracing::debug!(event_id, caller, "task event fan-out");
    let queued = match routing.calling_agent {
        Some(agent) => queue_for_calling_agent(ctx, agent, &payload).await,
        None => false,
    };
    let mut groups = Vec::new();
    if !queued {
        groups.push(format!("task_caller_{caller}"));
    }
    if root.is_none() {
        let organization = caller_organization(ctx, caller).await?;
        groups.push(format!("root_tasks_caller_{caller}"));
        groups.push(format!("root_tasks_org_{organization}"));
    }
    let mirrored = crate::caller_events::EventLike::from(&payload);
    publish(
        ctx,
        channels::TASK_EVENT,
        &TaskEventCreatedEvent {
            event: Some(payload),
            create: None,
        },
        groups,
    )
    .await;
    crate::transport::deliver_caller_event_to_webhook(ctx, caller, &mirrored).await;
    Ok(())
}

/// An agent was saved (`agent_post_save` → `broadcast_agent_update`): its organization's
/// agent feed re-fetches it.
pub async fn agent_saved(ctx: &Context, agent_id: i64, created: bool) {
    match sqlx::query_scalar::<_, i64>("SELECT organization_id FROM facade_agent WHERE id = $1")
        .bind(agent_id)
        .fetch_one(&ctx.db)
        .await
    {
        Ok(organization) => {
            publish(
                ctx,
                channels::AGENT_UPDATED,
                &CrudEvent::saved(agent_id, created),
                vec![format!("agents_for_{organization}")],
            )
            .await
        }
        Err(e) => tracing::error!(agent_id, "agent fan-out failed: {e}"),
    }
}

/// An agent was deleted (`agent_post_delete`). The row is gone, so its organization is passed in.
pub async fn agent_deleted(ctx: &Context, agent_id: i64, organization: i64) {
    publish(
        ctx,
        channels::AGENT_UPDATED,
        &CrudEvent::deleted(agent_id),
        vec![format!("agents_for_{organization}")],
    )
    .await;
}

#[derive(sqlx::FromRow)]
struct PatchRow {
    id: i64,
    state_id: i64,
    agent_id: Option<i64>,
    interface: String,
    ops: Value,
    global_rev: i32,
    session_id: Option<i64>,
    timestamp: DateTime<Utc>,
    task_id: Option<i64>,
    lifecycle: Option<String>,
    qualifiers: Option<sqlx::types::Json<Vec<String>>>,
}

/// An update of a state was recorded (`patch_post_save`, created only): its state's and its
/// agent's patch feeds, whole, so whoever follows applies its operations together.
pub async fn patch_created(ctx: &Context, patch_id: i64) {
    let patch: PatchRow = match sqlx::query_as(
        "SELECT id, state_id, agent_id, interface, ops, global_rev, session_id, timestamp,
                task_id, lifecycle, qualifiers
           FROM facade_patch WHERE id = $1",
    )
    .bind(patch_id)
    .fetch_one(&ctx.db)
    .await
    {
        Ok(patch) => patch,
        Err(e) => {
            tracing::error!(patch_id, "patch fan-out failed: {e}");
            return;
        }
    };
    let mut groups = vec![format!("patches_state_{}", patch.state_id)];
    if let Some(agent) = patch.agent_id {
        groups.push(format!("patches_agent_{agent}"));
    }
    publish(
        ctx,
        channels::PATCH,
        &PatchEvent {
            create: patch.id,
            state: patch.state_id,
            agent: patch.agent_id,
            interface: patch.interface,
            ops: patch.ops,
            global_rev: i64::from(patch.global_rev),
            session: patch.session_id,
            timestamp: Some(patch.timestamp),
            task: patch.task_id,
            lifecycle: patch.lifecycle,
            qualifiers: patch.qualifiers.map(|q| q.0).unwrap_or_default(),
        },
        groups,
    )
    .await;
}

/// A state was saved (`state_post_save`): its detail feed re-fetches it.
pub async fn state_saved(ctx: &Context, state_id: i64) {
    publish(
        ctx,
        channels::STATE_UPDATE,
        &StateUpdateEvent { state: state_id },
        vec![format!("state_{state_id}")],
    )
    .await;
}

fn implementation_groups(id: i64, agent_id: i64) -> Vec<String> {
    vec![
        format!("implementation_{id}"),
        format!("implementations_agent_{agent_id}"),
    ]
}

/// An implementation was saved (`implementation_post_save`): its detail feed and its agent's
/// implementation list.
pub async fn implementation_saved(ctx: &Context, id: i64, created: bool) {
    match sqlx::query_scalar::<_, i64>("SELECT agent_id FROM facade_implementation WHERE id = $1")
        .bind(id)
        .fetch_one(&ctx.db)
        .await
    {
        Ok(agent_id) => {
            publish(
                ctx,
                channels::NEW_IMPLEMENTATION,
                &CrudEvent::saved(id, created),
                implementation_groups(id, agent_id),
            )
            .await
        }
        Err(e) => tracing::error!(id, "implementation fan-out failed: {e}"),
    }
}

/// An implementation was deleted (`implementation_post_del`). The row is gone, so its agent
/// is passed in.
pub async fn implementation_deleted(ctx: &Context, id: i64, agent_id: i64) {
    publish(
        ctx,
        channels::NEW_IMPLEMENTATION,
        &CrudEvent::deleted(id),
        implementation_groups(id, agent_id),
    )
    .await;
}

/// A `post_save` / `post_delete` a transaction's writes fired, published once it commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    AgentSaved { id: i64, created: bool },
    AgentDeleted { id: i64, organization: i64 },
    ImplementationSaved { id: i64, created: bool },
    ImplementationDeleted { id: i64, agent_id: i64 },
    StateSaved { id: i64 },
}

/// The signals of one transaction, in the order Django would have fired them (`on_commit`).
/// A repeat of the same signal is dropped: Django fires one per `save()`, and a registration
/// saves an action several times over, each fan-out telling the feeds the same thing.
#[derive(Debug, Default)]
pub struct OnCommit(Vec<Signal>);

impl OnCommit {
    pub fn push(&mut self, signal: Signal) {
        if !self.0.contains(&signal) {
            self.0.push(signal);
        }
    }

    pub fn signals(&self) -> &[Signal] {
        &self.0
    }

    /// Publish, after the commit.
    pub async fn publish(self, ctx: &Context) {
        for signal in self.0 {
            match signal {
                Signal::AgentSaved { id, created } => agent_saved(ctx, id, created).await,
                Signal::AgentDeleted { id, organization } => {
                    agent_deleted(ctx, id, organization).await
                }
                Signal::ImplementationSaved { id, created } => {
                    implementation_saved(ctx, id, created).await
                }
                Signal::ImplementationDeleted { id, agent_id } => {
                    implementation_deleted(ctx, id, agent_id).await
                }
                Signal::StateSaved { id } => state_saved(ctx, id).await,
            }
        }
    }
}
