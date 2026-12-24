//! Retention: terminal task trees, processed signals and the commands of agents that never came
//! back are deleted past their horizon.
//!
//! A terminal ROOT task whose `finished_at` is past the horizon goes with its whole tree, their
//! events, instructs and patches (locks held and signals caused are released). A done root can
//! still have a live descendant (a cancel goes to the mother only), so roots with any not-done
//! member are skipped.
//!
//! Task retention is an operator's opt-in (zero, the default, keeps everything): deleting past
//! runs also removes them from replay. Ephemeral tasks (calls made with `ephemeral`, the runs of
//! a schedule with `ephemeral_runs`, and what they call) have their own, shorter horizon, which
//! is on by default: they are never replay candidates and would pile up forever. One that
//! returned a stored structure keeps its row, without its history: the data names its task.
//!
//! One batch per slow reaper tick, so a backlog drains over successive ticks and never in one
//! long transaction. Any number of replicas may run it: a root another one already deleted
//! simply matches nothing.

use std::time::Duration;

use crate::context::Context;
use crate::deletion;

/// How many roots (or signals) one batch deletes.
pub const BATCH: i64 = 500;

/// One retention pass: a batch of signals, of ephemeral tasks and of ordinary trees
/// (`sweep_terminal_tasks`). The trees swept.
pub async fn sweep(ctx: &Context) -> Result<usize, sqlx::Error> {
    sweep_signals(ctx).await?;
    sweep_commands(ctx).await?;
    let mut deleted = sweep_ephemeral(ctx, ctx.settings.ephemeral_task_retention).await?;
    deleted += sweep_tasks(ctx, ctx.settings.task_retention).await?;
    Ok(deleted)
}

/// How long an agent may be away before what was kept for it goes.
const COMMANDS_KEPT: Duration = Duration::from_secs(7 * 86_400);

/// Drop what waits for agents that never came back, older than [`COMMANDS_KEPT`]: an app that
/// was removed would be owed its answers forever. What an open task of the agent's own waits
/// for is left to the deadlines that end tasks. (An agent that does come back only sees that
/// some positions were never sent.)
pub async fn sweep_commands(ctx: &Context) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM facade_command WHERE id IN (
            SELECT c.id FROM facade_command c JOIN facade_agent a ON a.id = c.agent_id
             WHERE a.connected = false
               AND COALESCE(a.last_seen, c.created_at) < now() - make_interval(secs => $1)
               AND c.created_at < now() - make_interval(secs => $1)
               AND NOT EXISTS (SELECT 1 FROM facade_task t
                                WHERE t.id = c.task AND t.agent_id = c.agent_id AND NOT t.is_done)
             LIMIT $2)",
    )
    .bind(COMMANDS_KEPT.as_secs_f64())
    .bind(BATCH * 10)
    .execute(&ctx.db)
    .await?
    .rows_affected())
}

/// Drop one batch of processed signals past the signal horizon (`_sweep_signals`), with their
/// firing log; the runs they caused keep theirs as null.
pub async fn sweep_signals(ctx: &Context) -> Result<usize, sqlx::Error> {
    let retention = ctx.settings.signal_retention;
    if retention.is_zero() {
        return Ok(0);
    }
    let mut tx = ctx.db.begin().await?;
    let signals: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM facade_signal WHERE processed_at < now() - make_interval(secs => $1)
          LIMIT $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(retention.as_secs_f64())
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if signals.is_empty() {
        return Ok(0);
    }
    sqlx::query("UPDATE facade_task SET signal_id = NULL WHERE signal_id = ANY($1)")
        .bind(&signals)
        .execute(&mut *tx)
        .await?;
    // The firing log lives as long as its signal.
    sqlx::query("DELETE FROM facade_firing WHERE signal_id = ANY($1)")
        .bind(&signals)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM facade_signal WHERE id = ANY($1)")
        .bind(&signals)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(signals.len())
}

/// Prune one batch of ephemeral tasks (the topmost of each ephemeral subtree) older than
/// `retention`. One called by an ordinary task waits for the whole run: a run resumed after a
/// crash reads its children's results back. One without events was pruned before (every task that
/// ended has one). Zero disables it.
async fn sweep_ephemeral(ctx: &Context, retention: Duration) -> Result<usize, sqlx::Error> {
    if retention.is_zero() {
        return Ok(0);
    }
    let mut tx = ctx.db.begin().await?;
    let tops: Vec<i64> = sqlx::query_scalar(
        "SELECT t.id FROM facade_task t
           LEFT JOIN facade_task p ON p.id = t.parent_id
           LEFT JOIN facade_task r ON r.id = t.root_id
          WHERE t.ephemeral AND t.is_done
            AND t.finished_at < now() - make_interval(secs => $1)
            AND p.ephemeral IS NOT TRUE
            AND EXISTS (SELECT 1 FROM facade_taskevent e WHERE e.task_id = t.id)
            AND (r.id IS NULL OR (r.is_done AND r.finished_at < now() - make_interval(secs => $1)))
            AND NOT EXISTS (SELECT 1 FROM facade_task d
                             WHERE d.root_id = COALESCE(t.root_id, t.id) AND NOT d.is_done)
          LIMIT $2 FOR UPDATE OF t SKIP LOCKED",
    )
    .bind(retention.as_secs_f64())
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if tops.is_empty() {
        return Ok(0);
    }
    deletion::prune_tasks(&mut tx, &tops).await?;
    tx.commit().await?;
    tracing::info!(
        "Retention pruned {} ephemeral task(s) past {}s.",
        tops.len(),
        retention.as_secs()
    );
    Ok(tops.len())
}

/// Delete one batch of terminal root trees older than `retention` (`_sweep`). Zero disables it.
async fn sweep_tasks(ctx: &Context, retention: Duration) -> Result<usize, sqlx::Error> {
    if retention.is_zero() {
        return Ok(0);
    }
    let mut tx = ctx.db.begin().await?;
    let roots: Vec<i64> = sqlx::query_scalar(
        "SELECT t.id FROM facade_task t
          WHERE t.is_done AND t.root_id IS NULL AND t.finished_at < now() - make_interval(secs => $1)
            AND NOT EXISTS (SELECT 1 FROM facade_task d WHERE d.root_id = t.id AND NOT d.is_done)
          LIMIT $2 FOR UPDATE OF t SKIP LOCKED",
    )
    .bind(retention.as_secs_f64())
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    if roots.is_empty() {
        return Ok(0);
    }
    deletion::delete_tasks(&mut tx, &roots).await?;
    tx.commit().await?;
    tracing::info!(
        "Retention deleted {} terminal task tree(s) past {}s.",
        roots.len(),
        retention.as_secs()
    );
    Ok(roots.len())
}
