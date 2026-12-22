//! How long a shelved value lives: as long as the run it was made in. A drawer names the root
//! task it was shelved under. When that task ends, however it ends, its agents are told to drop
//! what the run shelved (`COLLECT`), in the transaction that ends it. A workflow done with a
//! value earlier says so (`COLLECT_REQUEST`).
//!
//! A value shelved outside a task has no run: it lives until the agent drops it or stops.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool};

use crate::consumers::agent_queue;
use crate::context::Context;
use crate::messages::ToAgent;
use crate::transport;

/// Tell the agents of these drawers, `(agent, resource id)`, to drop them: a command each, in
/// this transaction. Its connection finds the command by itself, nothing here is urgent.
async fn collect(conn: &mut PgConnection, drawers: Vec<(i64, String)>) -> Result<(), sqlx::Error> {
    let mut by_agent: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for (agent, drawer) in drawers {
        by_agent.entry(agent).or_default().push(drawer);
    }
    for (agent, drawers) in by_agent {
        tracing::debug!(agent, "collecting {} drawer(s)", drawers.len());
        let frame = transport::frame_text(ToAgent::Collect { drawers });
        agent_queue::push(&mut *conn, agent, &agent_queue::NewCommand::of(frame)).await?;
    }
    Ok(())
}

/// `task` is over: if it was a run's root, what the run shelved goes. A value of the run that is
/// shelved later is collected as it comes in ([`crate::registration::shelve`]).
pub async fn run_ended(conn: &mut PgConnection, task: i64) -> Result<(), sqlx::Error> {
    let drawers: Vec<(i64, String)> = sqlx::query_as(
        "SELECT s.agent_id, d.resource_id
           FROM facade_memorydrawer d
           JOIN facade_memoryshelve s ON s.id = d.shelve_id
           JOIN facade_agent a ON a.id = s.agent_id AND a.kind = 'WEBSOCKET'
          WHERE d.root_task = $1 AND d.resource_id IS NOT NULL ORDER BY d.id",
    )
    .bind(task)
    .fetch_all(&mut *conn)
    .await?;
    collect(conn, drawers).await
}

/// `COLLECT_REQUEST`: the task `parent` of `agent` is done with `drawers`. Only its own run's go:
/// another run's are not this one's to drop.
pub async fn collect_from_run(
    ctx: &Context,
    agent: i64,
    parent: &str,
    drawers: &[String],
) -> Result<(), sqlx::Error> {
    let Ok(parent) = parent.parse::<i64>() else {
        return Ok(());
    };
    let mut tx = ctx.db.begin().await?;
    let own: Vec<(i64, String)> = sqlx::query_as(
        "SELECT s.agent_id, d.resource_id
           FROM facade_task t
           JOIN facade_memorydrawer d ON d.root_task = COALESCE(t.root_id, t.id)
           JOIN facade_memoryshelve s ON s.id = d.shelve_id
           JOIN facade_agent a ON a.id = s.agent_id AND a.kind = 'WEBSOCKET'
          WHERE t.id = $1 AND t.agent_id = $2 AND d.resource_id = ANY($3) ORDER BY d.id",
    )
    .bind(parent)
    .bind(agent)
    .bind(drawers)
    .fetch_all(&mut *tx)
    .await?;
    if own.len() < drawers.len() {
        tracing::info!(
            agent,
            parent,
            "{} of {} drawers to collect are not this run's",
            drawers.len() - own.len(),
            drawers.len()
        );
    }
    let holders: std::collections::BTreeSet<i64> = own.iter().map(|(agent, _)| *agent).collect();
    collect(&mut tx, own).await?;
    tx.commit().await?;
    for holder in holders {
        agent_queue::wake(ctx, holder).await;
    }
    Ok(())
}

/// What `args` refer to, however deep: `(identifier, object)` of each reference in them.
fn references<'a>(value: &'a Value, found: &mut (Vec<&'a str>, Vec<&'a str>)) {
    match value {
        Value::Object(map) => {
            let text = |key| map.get(key).and_then(Value::as_str);
            if let (Some(identifier), Some(object)) = (text("__identifier"), text("object")) {
                found.0.push(identifier);
                found.1.push(object);
            } else {
                map.values().for_each(|value| references(value, found));
            }
        }
        Value::Array(items) => items.iter().for_each(|item| references(item, found)),
        _ => {}
    }
}

/// The agents that hold what `args` refer to in memory: only they can be given it. One whose
/// process is gone holds nothing any more, so a reference to that names nobody, and the agent
/// that gets the call says that the object is gone.
pub async fn holders(
    db: &PgPool,
    organization: i64,
    args: &Map<String, Value>,
) -> Result<Vec<i64>, sqlx::Error> {
    let mut found = (vec![], vec![]);
    args.values()
        .for_each(|value| references(value, &mut found));
    if found.0.is_empty() {
        return Ok(vec![]);
    }
    sqlx::query_scalar(
        "SELECT DISTINCT s.agent_id
           FROM unnest($2::text[], $3::text[]) AS named(identifier, object)
           JOIN facade_memorydrawer d ON d.resource_id = named.object AND d.identifier = named.identifier
           JOIN facade_memoryshelve s ON s.id = d.shelve_id
           JOIN facade_agent a ON a.id = s.agent_id
          WHERE a.organization_id = $1 AND d.agent_minted ORDER BY 1",
    )
    .bind(organization)
    .bind(found.0)
    .bind(found.1)
    .fetch_all(db)
    .await
}

/// Whether the run `root` is over. Its end waits until this transaction is through, so that a
/// value shelved in it is there when the run ends, or finds it ended.
pub async fn run_is_over(conn: &mut PgConnection, root: i64) -> Result<bool, sqlx::Error> {
    let done: Option<bool> =
        sqlx::query_scalar("SELECT is_done FROM facade_task WHERE id = $1 FOR SHARE")
            .bind(root)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(done.unwrap_or(true))
}
