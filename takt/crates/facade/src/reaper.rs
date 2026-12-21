//! The reconciler: every deadline fires from here, and every run a schedule or a signal is owed.
//!
//! No deadline lives in a process-local timer. Each starts at a database column, and this loop
//! acts on it once it has passed:
//!
//! | sweep                             | acts on              | setting               |
//! |-----------------------------------|----------------------|-----------------------|
//! | `forgive_outage`                  | `SweepBeat.at`: takt itself was away | —     |
//! | `reconcile_stale_agents`          | `Agent.last_seen`    | `agent_stale_after`   |
//! | `reconcile_disconnected_agents`   | `Agent.last_seen`    | `grace`               |
//! | `live_implementations::drain`     | `facade_actionlivenessdirty` (marks a notice missed) | — |
//! | `refill_schedules`                | a schedule without an open run | (the schedule's own) |
//! | `fire_triggers`                   | an unprocessed signal | `trigger_max_depth`  |
//! | `remind_upcoming_tasks`           | `Task.not_before`    | `remind_before_seconds` |
//! | `dispatch_due_tasks`              | `Task.not_before`    | (the task's own)      |
//! | `release_met`                     | a task held for a wait | —                   |
//! | `locks::settle`                   | a lock of a task that is over | —            |
//! | `locks::look_again`               | a move that waits for a place | —            |
//! | `reconcile_unpicked_tasks`        | `Task.dispatched_at` | `pickup_deadline`     |
//! | `reconcile_unreachable_assigns`   | `Task.dispatched_at` | `pickup_deadline`     |
//! | `escalate_due_controls`           | `Task.interrupt_at`  | `control_deadline`    |
//! | `session::deadman::sweep`         | `CallerSession.last_seen` | (the task's `deadman_seconds`) |
//! | `number_unnumbered_events`        | `TaskEvent.task_seq IS NULL` | —                  |
//! | `finish_ends`                     | an end whose second half is missing | —      |
//! | `expire_disconnected_tasks`       | `Task.dispatched_at` | `disconnected_expiry` |
//! | `retention::sweep` (every 60th tick) | `Task.finished_at`, `Signal.processed_at` | `task_retention`, `ephemeral_task_retention`, `signal_retention` |
//!
//! What needs the rekuest server is asked of it when due (`upkeep`): provisioning the hub's
//! services as agents.
//!
//! Deliberately: a reaper that starts heals whatever an earlier one left behind on its first
//! tick, which runs at once; a reaper may die at any instant and nothing pending dies with it; any
//! number may run, since every transition is a row-locked claim with one winner. The redis tick
//! token only keeps N reapers from scanning the same rows in the same second.

use std::sync::OnceLock;
use std::time::Duration;

use crate::clock;
use crate::context::Context;
use crate::persist::reconcile;
use crate::redis_keys;
use crate::{live_implementations, retention, schedules, triggers};

/// How many rows one task sweep takes per tick; the next tick drains the rest.
const SWEEP_LIMIT: i64 = 200;
/// How many schedules or signals one tick plans.
const PLAN_LIMIT: i64 = 100;

/// The ordered sweeps (`_sweeps`). Agents before tasks: healing a stuck-connected agent is what
/// makes its work visible to the task sweeps of the same tick.
pub const SWEEPS: [&str; 17] = [
    "stale agents",
    "disconnected agents",
    // After the agent sweeps, whose revokes it counts; normally a notice drained it already.
    "live implementations",
    // Before the due tasks: a run a schedule is given or a signal fires this tick is dispatched
    // by the same tick when it is already due.
    "schedules",
    "triggers",
    "upcoming tasks",
    "due tasks",
    "met waits",
    "locks",
    "things in the way",
    "unpicked tasks",
    "unreachable assigns",
    "due controls",
    // After the controls: a dead man cancel is a control, escalated by the next tick's sweep.
    "dead man",
    "expired tasks",
    "unfinished ends",
    // An older takt still writing during a rolling deploy leaves events without a number; a
    // session's replay reads by number, and its check finds them once they have one.
    "unnumbered events",
];

/// Retention runs on every Nth tick: the deadlines above want responsiveness, a retention
/// horizon is measured in days.
const RETENTION_EVERY_N_TICKS: u64 = 60;

/// Run one sweep by name; the count it acted on.
pub async fn run_sweep(ctx: &Context, name: &str) -> Result<usize, sqlx::Error> {
    match name {
        "stale agents" => reconcile::reconcile_stale_agents(ctx).await,
        "disconnected agents" => reconcile::reconcile_disconnected_agents(ctx).await,
        "unfinished ends" => reconcile::finish_ends(ctx, SWEEP_LIMIT).await,
        "live implementations" => live_implementations::drain(ctx).await,
        "schedules" => schedules::refill_schedules(ctx, PLAN_LIMIT).await,
        "triggers" => triggers::fire_triggers(ctx, PLAN_LIMIT).await,
        "upcoming tasks" => crate::reminders::remind_upcoming_tasks(ctx, SWEEP_LIMIT).await,
        "due tasks" => reconcile::dispatch_due_tasks(ctx, SWEEP_LIMIT).await,
        "met waits" => reconcile::release_met(ctx, SWEEP_LIMIT).await,
        "locks" => crate::locks::settle(ctx).await,
        "things in the way" => crate::locks::look_again(ctx).await.map(|_| 0),
        "unpicked tasks" => reconcile::reconcile_unpicked_tasks(ctx, SWEEP_LIMIT).await,
        "unreachable assigns" => reconcile::reconcile_unreachable_assigns(ctx, SWEEP_LIMIT).await,
        "due controls" => reconcile::escalate_due_controls(ctx, SWEEP_LIMIT).await,
        "dead man" => crate::session::deadman::sweep(ctx, SWEEP_LIMIT).await,
        "unnumbered events" => crate::persist::transitions::number_unnumbered_events(&ctx.db)
            .await
            .map(|numbered| numbered as usize),
        "expired tasks" => reconcile::expire_disconnected_tasks(ctx, SWEEP_LIMIT).await,
        other => unreachable!("no sweep named {other:?}"),
    }
}

/// One full pass (`run_sweeps`). Every sweep is isolated: one failing never starves the others.
///
/// A backend whose clock drifted does not sweep at all: every sweep decides whether some other
/// backend's agent is dead by comparing timestamps, so a skewed clock makes a wrong decision,
/// not a late one (see [`clock`]). Skipping is safe: the deadlines are in the database, and a
/// correctly clocked backend acts on them. Returns whether it swept.
pub async fn run_sweeps(ctx: &Context) -> bool {
    let limit = clock::max_skew_seconds(&ctx.settings);
    if let Some(skew) = clock::check_skew(&ctx.db).await {
        if skew.abs() > limit {
            tracing::error!(
                "Clock is {skew:.1}s off the database (limit {limit:.1}s) — skipping the sweeps. Check NTP on this host."
            );
            return false;
        }
    }
    // Not one of the sweeps, which go on when another fails: unforgiven, they would give up the
    // work of every agent that waited for takt to come back.
    match reconcile::forgive_outage(ctx).await {
        Ok(0) => {}
        Ok(forgiven) => {
            tracing::warn!("Reaper: takt was away; {forgiven} agents get their time again")
        }
        Err(e) => {
            tracing::error!("Reaper: not sweeping, whether takt was away is unknown: {e}");
            return false;
        }
    }
    for name in SWEEPS {
        match run_sweep(ctx, name).await {
            Ok(0) => {}
            Ok(acted) => tracing::info!("Reaper: {name} → {acted}"),
            Err(e) => tracing::error!("Reaper sweep {name:?} failed; continuing: {e}"),
        }
    }
    true
}

/// This process, as the tick token's holder.
fn process_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// Whether this backend sweeps this tick (`_take_tick_token`): work de-duplication across
/// backends, nothing more. `SET NX PX`: the first backend to tick holds the token for most of
/// one interval, the others skip; the holder dying costs at most one interval. Any redis
/// problem: sweep anyway.
pub async fn take_tick_token(ctx: &Context) -> bool {
    let px = ((ctx.settings.sweep_interval.as_secs_f64() * 800.0) as u64).max(1);
    let mut redis = ctx.redis.clone();
    let taken: redis::RedisResult<Option<String>> = redis::cmd("SET")
        .arg(redis_keys::key(&ctx.settings, &[&"reaper", &"tick"]))
        .arg(process_id())
        .arg("NX")
        .arg("PX")
        .arg(px)
        .query_async(&mut redis)
        .await;
    match taken {
        Ok(taken) => taken.is_some(),
        Err(e) => {
            tracing::debug!("reaper tick token unavailable; sweeping anyway: {e}");
            true
        }
    }
}

/// Sweep forever, every `sweep_interval` (`run_forever`). The first pass runs almost at once
/// (after a little jitter, so reapers started together do not tick in lockstep): it is what heals
/// everything a previous process left behind.
pub async fn run_forever(ctx: Context) {
    let jitter = uuid::Uuid::new_v4().as_u128() % 500;
    tokio::time::sleep(Duration::from_millis(jitter as u64)).await;
    let mut tick: u64 = 0;
    loop {
        if take_tick_token(&ctx).await {
            run_sweeps(&ctx).await;
            tick += 1;
            if tick.is_multiple_of(RETENTION_EVERY_N_TICKS) {
                if let Err(e) = retention::sweep(&ctx).await {
                    tracing::error!("Retention sweep failed; continuing: {e}");
                }
            }
        }
        tokio::time::sleep(ctx.settings.sweep_interval).await;
    }
}
