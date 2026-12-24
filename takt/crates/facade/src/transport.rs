//! The one place that knows how to reach an agent (`facade/transport.py`'s `deliver_to_agent`).
//!
//! A WEBSOCKET agent's commands are kept in the database until it acknowledges them, which
//! also holds them while it is offline; the connection holding its lease sends them
//! (`consumers::agent_queue`). A WEBHOOK agent is reached by a signed POST ([`crate::hooks`]);
//! one that fails is reported undelivered, so a dispatch leaves `dispatched_at` NULL and the
//! pickup watchdog owns the retry.
//!
//! The publishing half of `transport.py` (`publish_task_event`) is `signals::task_event_created`.
//! Routing is read fresh on every delivery, never cached: an agent that flipped WEBSOCKET →
//! WEBHOOK must not have its commands kept for a socket that reads them no more.

use crate::consumers::agent_queue;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use sqlx::PgConnection;
use tokio::sync::oneshot;

use crate::caller_events::{build_execution_event, EventLike};
use crate::context::Context;
use crate::hooks::{self, HookTarget};
use crate::messages::{Assign, ToAgent, ToAgentFrame};

/// `AgentKind.WEBHOOK`.
pub const WEBHOOK: &str = "WEBHOOK";
/// A person's agent: nothing is delivered, its work waits in their inbox.
pub const HUMAN: &str = "HUMAN";
/// A thing: its builtins run here, at once (`things`).
pub const THING: &str = "THING";

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    #[error("agent lookup: {0}")]
    Database(#[from] sqlx::Error),
    #[error("priority lane: {0}")]
    Redis(#[from] redis::RedisError),
}

/// A message as `model_dump_json()` writes it: a fresh `id`, the `type`, the fields.
pub fn frame_text(message: ToAgent) -> String {
    let message = match message {
        // The frame carries the id; an Assign's own must stay unset or it would appear twice.
        ToAgent::Assign(mut assign) => {
            assign.id = None;
            ToAgent::Assign(assign)
        }
        message => message,
    };
    serde_json::to_string(&ToAgentFrame {
        id: Some(uuid::Uuid::new_v4().to_string()),
        // A command's position is the drain's to stamp, when it sends it.
        pos: None,
        message,
    })
    .expect("a ToAgent frame serializes")
}

/// Whether an agent of this kind has its commands kept for its socket.
fn is_socket(kind: &str) -> bool {
    !matches!(kind, WEBHOOK | HUMAN | THING)
}

/// What is left to do for an `ASSIGN` once the transaction that handed it over is committed
/// ([`crate::backend::handed_over`]).
pub enum Handover {
    /// Kept among the agent's commands, in that transaction: its connection is woken.
    Kept,
    /// Its agent has no commands: it is sent ([`crate::backend::dispatch`]).
    ToSend(Box<Assign>),
}

/// Hand an `ASSIGN` over in the transaction that makes its task a dispatched one: a socket
/// agent's is a command written with it, so neither is there without the other.
pub async fn hand_over(
    conn: &mut PgConnection,
    agent: i64,
    assign: Assign,
) -> Result<Handover, sqlx::Error> {
    let kind: String = sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1")
        .bind(agent)
        .fetch_one(&mut *conn)
        .await?;
    hand_over_to(conn, agent, &kind, assign).await
}

/// [`hand_over`] to an agent of `kind`, which an assign read with everything else about it a
/// moment ago.
pub async fn hand_over_to(
    conn: &mut PgConnection,
    agent: i64,
    kind: &str,
    assign: Assign,
) -> Result<Handover, sqlx::Error> {
    let assign = Box::new(assign);
    if !is_socket(kind) {
        return Ok(Handover::ToSend(assign));
    }
    let command = agent_queue::NewCommand::of(frame_text(ToAgent::Assign(assign)));
    agent_queue::push(&mut *conn, agent, &command).await?;
    Ok(Handover::Kept)
}

/// Send one message to `agent` over its transport (`deliver_to_agent`). Whether the transport
/// accepted it; a command that could not be kept is an error. `priority` (a
/// question, an order to a connection) jumps the backlog and is kept by nobody.
pub async fn deliver_to_agent(
    ctx: &Context,
    agent: i64,
    message: ToAgent,
    priority: bool,
) -> Result<bool, DeliveryError> {
    let kind: String = sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1")
        .bind(agent)
        .fetch_one(&ctx.db)
        .await?;
    if kind == HUMAN {
        // Nobody to send to: the person reads their inbox and reports over GraphQL.
        return Ok(true);
    }
    if kind == THING {
        // Nobody to send to: the server runs a thing's builtins, after this delivery returns.
        if let ToAgent::Assign(assign) = message {
            tokio::spawn(crate::things::run(ctx.clone(), agent, *assign));
        }
        return Ok(true);
    }
    if kind == WEBHOOK {
        // Behind what is on its way already, `priority` or not. Only a question
        // waits to hear whether it arrived.
        let arrival = send_to_hook(ctx, agent, message).await?;
        return Ok(match arrival {
            Some(arrival) if priority => arrival.await.unwrap_or(false),
            arrival => arrival.is_some(),
        });
    }
    if priority {
        let mut redis = ctx.redis.clone();
        agent_queue::push_priority(&mut redis, &ctx.settings, agent, &frame_text(message)).await?;
        return Ok(true);
    }
    let command = agent_queue::NewCommand::of(frame_text(message));
    agent_queue::push(&ctx.db, agent, &command).await?;
    agent_queue::wake(ctx, agent).await;
    Ok(true)
}

/// Put a message in a HookAgent's lane ([`hooks::deliver_in_order`]).
async fn send_to_hook(
    ctx: &Context,
    agent: i64,
    message: ToAgent,
) -> Result<Option<oneshot::Receiver<bool>>, sqlx::Error> {
    let target = hook_target(ctx, agent).await?;
    Ok(hooks::deliver_in_order(
        &ctx.settings,
        &target,
        frame_text(message),
    ))
}

/// Send a task's `ASSIGN` to a HookAgent. One that does not arrive is recorded as never having
/// left (`dispatched_at` NULL): the pickup watchdog's.
pub async fn assign_to_hook(
    ctx: &Context,
    task: i64,
    agent: i64,
    assign: Assign,
) -> Result<(), sqlx::Error> {
    let arrival = send_to_hook(ctx, agent, ToAgent::Assign(Box::new(assign))).await?;
    let db = ctx.db.clone();
    tokio::spawn(async move {
        let arrived = match arrival {
            Some(arrival) => arrival.await.unwrap_or(false),
            None => false,
        };
        if arrived {
            return;
        }
        if let Err(e) = sqlx::query(
            "UPDATE facade_task SET dispatched_at = NULL
              WHERE id = $1 AND is_done = false AND picked_up_at IS NULL",
        )
        .bind(task)
        .execute(&db)
        .await
        {
            tracing::error!(task, "recording an undelivered dispatch failed: {e}");
        }
    });
    Ok(())
}

/// The routing row of a HookAgent, read fresh (`get_agent_for_delivery`).
async fn hook_target(ctx: &Context, agent: i64) -> Result<HookTarget, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.hook_url, a.hook_url_secret, c.client_id
           FROM facade_agent a JOIN authentikate_client c ON c.id = a.client_id WHERE a.id = $1",
    )
    .bind(agent)
    .fetch_one(&ctx.db)
    .await
}

/// How long "this caller has no HookAgent" (or has this one) is believed (`_WEBHOOK_LOOKUP_TTL`):
/// almost no caller has one, and a stale answer costs a best-effort mirror, never the event.
const WEBHOOK_LOOKUP_TTL: Duration = Duration::from_secs(5);
const WEBHOOK_LOOKUP_MAX: usize = 4096;

type WebhookCache = Mutex<HashMap<i64, (Instant, Option<HookTarget>)>>;

fn webhook_cache() -> &'static WebhookCache {
    static CACHE: OnceLock<WebhookCache> = OnceLock::new();
    CACHE.get_or_init(WebhookCache::default)
}

/// The caller's HookAgent, if it has one (`_get_webhook_agent_for_caller`).
async fn webhook_agent_for_caller(
    ctx: &Context,
    caller: i64,
) -> Result<Option<HookTarget>, sqlx::Error> {
    if let Some((at, target)) = webhook_cache().lock().expect("webhook cache").get(&caller) {
        if at.elapsed() < WEBHOOK_LOOKUP_TTL {
            return Ok(target.clone());
        }
    }
    let target: Option<HookTarget> = sqlx::query_as(
        "SELECT a.id, a.hook_url, a.hook_url_secret, cl.client_id
           FROM facade_caller c
           JOIN facade_agent a ON a.client_id = c.client_id AND a.user_id = c.user_id
                              AND a.organization_id = c.organization_id
           JOIN authentikate_client cl ON cl.id = a.client_id
          WHERE c.id = $1 AND a.kind = 'WEBHOOK' AND a.hook_url IS NOT NULL AND a.hook_url <> ''
          ORDER BY a.id LIMIT 1",
    )
    .bind(caller)
    .fetch_optional(&ctx.db)
    .await?;
    let mut cache = webhook_cache().lock().expect("webhook cache");
    if cache.len() >= WEBHOOK_LOOKUP_MAX {
        cache.clear();
    }
    cache.insert(caller, (Instant::now(), target.clone()));
    Ok(target)
}

/// If the task's caller is a HookAgent, POST it the event's mirror
/// (`_deliver_caller_event_to_webhook`). Best effort, like every mirror.
pub async fn deliver_caller_event_to_webhook(ctx: &Context, caller: i64, event: &EventLike) {
    let target = match webhook_agent_for_caller(ctx, caller).await {
        Ok(Some(target)) => target,
        Ok(None) => return,
        Err(e) => {
            tracing::error!(caller, "looking up the caller's HookAgent failed: {e}");
            return;
        }
    };
    if let Some(mirror) = build_execution_event(event) {
        hooks::deliver_in_order(&ctx.settings, &target, frame_text(mirror));
    }
}

/// Deliver, never failing (`AgentConsumer.broadcast` at the best-effort call sites): a failure
/// is logged and reported as not delivered.
pub async fn broadcast(ctx: &Context, agent: i64, message: ToAgent, priority: bool) -> bool {
    match deliver_to_agent(ctx, agent, message, priority).await {
        Ok(delivered) => delivered,
        Err(e) => {
            tracing::error!(agent, "delivering to agent {agent} failed: {e}");
            false
        }
    }
}

/// Tell the connection an agent has now to leave (`BOUNCE`, `KICK`). An order to a connection,
/// not a command to the agent: it has no position, is not kept until acknowledged, and one
/// given before a connection was made is not for it (the drain drops it,
/// `agent_queue::is_connection_order`). On the command stream it would be sent again on every
/// reconnect, as leaving is all an agent does with it.
pub async fn order_connection(ctx: &Context, agent: i64, order: ToAgent) -> bool {
    broadcast(ctx, agent, order, true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn an_assign_carries_one_id() {
        let text = frame_text(ToAgent::Assign(Box::new(Assign {
            id: Some("inner".into()),
            interface: "echo".into(),
            task: "1".into(),
            root: None,
            parent: None,
            resolution: None,
            step: None,
            capture: Some(false),
            reference: None,
            args: Default::default(),
            message: None,
            user: "u".into(),
            assigner: None,
            org: "o".into(),
            action: "h".into(),
            implementation: "2".into(),
            token: None,
            traceparent: None,
            resume: None,
            state_requires: vec![],
            held_locks: vec![],
        })));
        assert_eq!(text.matches("\"id\"").count(), 1);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "ASSIGN");
        assert_ne!(value["id"], "inner");
    }
}
