//! The sweeps, against a database the Python server migrated: the reclaim grace, the stale-agent
//! revoke, the pickup watchdog, workflow resume, control escalation, delayed tasks, expiry and
//! the reaper pass (the behaviour of `tests/agent/test_reclaim_grace.py`, `test_liveness.py`,
//! `test_pickup_watchdog.py`, `test_workflow_resume.py`, `test_auto_interrupt.py` and
//! `test_delayed_tasks.py`). Needs `TAKT_TEST_DATABASE_URL` and `TAKT_TEST_REDIS_URL`
//! (`eval "$(scripts/test-db.sh)"`).
//!
//! Every sweep scans the whole database, so the tests take turns ([`serial`]) and assert on
//! their own rows, never on a sweep's count unless nothing else can be due. Deadlines are
//! passed by backdating rows, not by sleeping.

use std::sync::Arc;
use std::time::Duration;

use authentikate::base_models::StaticToken;
use facade::consumers::agent_queue;
use facade::consumers::connections::Connections;
use facade::persist::{leases, reconcile};
use facade::settings::Settings;
use facade::{clock, reaper, Context};
use serde_json::{json, Value};

/// Large enough that rows other tests (or runs) left behind cannot crowd ours out.
const LIMIT: i64 = 100_000;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

/// Deadlines short enough to pass by backdating rows ten seconds, and long enough that a row
/// made during the test never passes one on its own.
fn settings() -> Settings {
    Settings {
        grace: Duration::ZERO,
        pickup_deadline: Duration::from_secs(5),
        disconnected_expiry: Duration::from_secs(5),
        control_deadline: Duration::from_secs(60),
        ..Settings::default()
    }
}

async fn context(settings: Settings) -> Option<Context> {
    let db_url = std::env::var("TAKT_TEST_DATABASE_URL").ok()?;
    let redis_url = std::env::var("TAKT_TEST_REDIS_URL").ok()?;
    let db = sqlx::PgPool::connect(&db_url)
        .await
        .expect("the test database answers");
    let redis_client = redis::Client::open(redis_url).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client.clone())
        .await
        .unwrap();
    let auth =
        authentikate::AuthentikateSettings::prepare(&json!({"audience": "rekuest"}), true).unwrap();
    let channel_layer = kante::ChannelLayer::new(
        redis_client.clone(),
        kante::ChannelLayerConfig {
            prefix: "rekuest".into(),
            ..kante::ChannelLayerConfig::default()
        },
    )
    .await
    .unwrap();
    Some(Context {
        db,
        redis,
        redis_client,
        settings: Arc::new(settings),
        verifier: Arc::new(authentikate::Verifier::new(auth)),
        connections: Connections::default(),
        channel_layer,
    })
}

/// A fresh agent (through the real token expansion and `ensure_agent`) and an action.
async fn agent(ctx: &Context) -> (i64, i64) {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let spec: StaticToken = serde_json::from_value(json!({
        "sub": format!("s-{unique}"), "iss": "sweeps-tests", "org": format!("o-{unique}"),
        "client_id": format!("c-{unique}"), "client_app": format!("a-{unique}"), "client_release": "1",
    }))
    .unwrap();
    let token = spec.to_token(chrono::Utc::now(), "raw");
    let identity = authentikate::expand::expand_token_context(&ctx.db, &token)
        .await
        .unwrap();
    let agent = facade::registration::ensure_agent(
        &ctx.db,
        identity.client,
        identity.user,
        identity.organization,
    )
    .await
    .unwrap();
    let action: i64 = sqlx::query_scalar(
        "INSERT INTO facade_action (defined_at, key, version, pure, idempotent, stateful,
                                    kind, name, description, scope, hash, args, returns,
                                    arg_count, return_count, app_id, organization_id)
         SELECT now(), $2, '1', false, false, false, 'FUNCTION', 'act', '', 'GLOBAL', $2,
                '[]', '[]', 0, 0, a.app_id, a.organization_id FROM facade_agent a WHERE a.id = $1
         RETURNING id",
    )
    .bind(agent)
    .bind(format!("act-{unique}"))
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    // Agent ids come back after the test database is reset: so could a queue left behind.
    let mut redis = ctx.redis.clone();
    let _: () = redis::cmd("DEL")
        .arg(&agent_queue::keys(&ctx.settings, agent)[..])
        .query_async(&mut redis)
        .await
        .unwrap();
    (agent, action)
}

/// The agent's implementation of the action, run as `execution`, at `code_hash`.
async fn implementation(ctx: &Context, agent: i64, action: i64, execution: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO facade_implementation (interface, higher_order_config, created_at,
                                            updated_at, diagnostics, needs_token, effects, execution,
                                            code_hash, action_id, agent_id)
         SELECT 'do_it', '{}', now(), now(), '[]', false, 'UNKNOWN', $3, 'h1',
                $2, a.id FROM facade_agent a WHERE a.id = $1
         RETURNING id",
    )
    .bind(agent)
    .bind(action)
    .bind(execution)
    .fetch_one(&ctx.db)
    .await
    .unwrap()
}

/// An open task of `agent`, QUEUED and dispatched once, as `assign` leaves it. No caller and no
/// implementation: its Assign cannot be rebuilt.
async fn task(ctx: &Context, agent: i64, action: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO facade_task (acted_on, ephemeral, reference, resumes, capture, is_higher_order_child,
                                  latest_event_kind, latest_instruct_kind, is_done, created_at,
                                  updated_at, revision, step, dispatch_attempts, trigger_depth, action_id, agent_id,
                                  dispatched_at, args)
         VALUES ('{}', false, $3, 0, false, false, 'QUEUED', 'ASSIGN', false, now(), now(), 0, false, 1, 0,
                 $2, $1, now(), '{\"x\": 1}')
         RETURNING id",
    )
    .bind(agent)
    .bind(action)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(&ctx.db)
    .await
    .unwrap()
}

/// A task whose Assign can be rebuilt: the agent's own caller, through `implementation`.
async fn assignable(ctx: &Context, agent: i64, action: i64, implementation: i64) -> i64 {
    let task = task(ctx, agent, action).await;
    let caller = facade::persist::caller_ops::get_or_create_caller_id(&ctx.db, agent)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE facade_task SET caller_id = $2, implementation_id = $3, code_hash = 'h1' WHERE id = $1",
    )
    .bind(task)
    .bind(caller)
    .bind(implementation)
    .execute(&ctx.db)
    .await
    .unwrap();
    task
}

/// The agent picked the task up and started it.
async fn start(ctx: &Context, task: i64) {
    sqlx::query(
        "UPDATE facade_task SET picked_up_at = now(), latest_event_kind = 'STARTED' WHERE id = $1",
    )
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO facade_taskevent (task_id, kind, created_at, step) VALUES ($1, 'STARTED', now(), 1)",
    )
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();
}

/// Set the agent's liveness: `connected`, last seen `seconds_ago`.
async fn seen(ctx: &Context, agent: i64, connected: bool, seconds_ago: i64) {
    sqlx::query(
        "UPDATE facade_agent SET connected = $2, last_seen = now() - make_interval(secs => $3) WHERE id = $1",
    )
    .bind(agent)
    .bind(connected)
    .bind(seconds_ago as f64)
    .execute(&ctx.db)
    .await
    .unwrap();
}

/// Move the task's pickup clock `seconds` into the past.
async fn backdate(ctx: &Context, task: i64, seconds: i64) {
    sqlx::query(
        "UPDATE facade_task SET dispatched_at = dispatched_at - make_interval(secs => $2),
                                created_at = created_at - make_interval(secs => $2) WHERE id = $1",
    )
    .bind(task)
    .bind(seconds as f64)
    .execute(&ctx.db)
    .await
    .unwrap();
}

async fn kinds(ctx: &Context, task: i64) -> Vec<String> {
    sqlx::query_scalar("SELECT kind FROM facade_taskevent WHERE task_id = $1 ORDER BY id")
        .bind(task)
        .fetch_all(&ctx.db)
        .await
        .unwrap()
}

/// The last event of `kind`: its message and value.
async fn event(ctx: &Context, task: i64, kind: &str) -> (Option<String>, Option<Value>) {
    let (message, value): (Option<String>, Option<sqlx::types::Json<Value>>) = sqlx::query_as(
        "SELECT message, value FROM facade_taskevent WHERE task_id = $1 AND kind = $2 ORDER BY id DESC LIMIT 1",
    )
    .bind(task)
    .bind(kind)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    (message, value.map(|v| v.0))
}

async fn state(ctx: &Context, task: i64) -> (String, bool) {
    sqlx::query_as("SELECT latest_event_kind, is_done FROM facade_task WHERE id = $1")
        .bind(task)
        .fetch_one(&ctx.db)
        .await
        .unwrap()
}

/// The frames waiting in the agent's queue, oldest first.
async fn queued(ctx: &Context, agent: i64) -> Vec<Value> {
    let frames = agent_queue::pending(&ctx.db, agent).await.unwrap();
    frames
        .iter()
        .map(|frame| serde_json::from_str(frame).unwrap())
        .collect()
}

// -- the reclaim grace (test_reclaim_grace.py) ------------------------------------------------

#[tokio::test]
async fn a_fresh_process_leaves_the_old_work_lost_and_the_undelivered_queued() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let running = task(&ctx, agent, action).await;
    start(&ctx, running).await;
    let waiting = task(&ctx, agent, action).await;

    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    leases::release_lease(&ctx.db, agent, "c1").await.unwrap();
    let claim = leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c2", Some("S2"), false)
        .await
        .unwrap();
    assert_eq!(
        claim.orphaned,
        vec![running],
        "only what it had picked up is orphaned"
    );
    assert!(
        claim.inquiries.is_empty(),
        "a new process is not asked about the old one's work"
    );
    reconcile::fail_and_cascade_inflight(&ctx, &claim.orphaned)
        .await
        .unwrap();

    assert_eq!(state(&ctx, running).await, ("LOST".into(), true));
    let (message, value) = event(&ctx, running, "LOST").await;
    assert_eq!(
        message.as_deref(),
        Some("Its agent died while it ran; how it ended is unknown.")
    );
    assert_eq!(value.unwrap()["started"], json!(true));
    assert_eq!(kinds(&ctx, waiting).await, Vec::<String>::new());
    assert_eq!(state(&ctx, waiting).await, ("QUEUED".into(), false));
}

#[tokio::test]
async fn a_takeover_cut_short_is_settled_by_the_next_connection() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let running = task(&ctx, agent, action).await;
    start(&ctx, running).await;
    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    leases::release_lease(&ctx.db, agent, "c1").await.unwrap();

    // The new process gets the lease, and the backend dies before the old work is settled.
    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c2", Some("S2"), false)
        .await
        .unwrap();
    leases::release_lease(&ctx.db, agent, "c2").await.unwrap();

    let claim = leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c3", Some("S2"), false)
        .await
        .unwrap();
    assert_eq!(
        claim.orphaned,
        vec![running],
        "still the old process's work"
    );
    assert!(
        !leases::adopt_session(&ctx.db, agent, "c2", Some("S2"))
            .await
            .unwrap(),
        "a connection without the lease adopts nothing"
    );
    assert!(leases::adopt_session(&ctx.db, agent, "c3", Some("S2"))
        .await
        .unwrap());
    leases::release_lease(&ctx.db, agent, "c3").await.unwrap();
    let claim = leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c4", Some("S2"), false)
        .await
        .unwrap();
    assert!(
        claim.orphaned.is_empty(),
        "settled: S2 is the agent's process"
    );
}

#[tokio::test]
async fn a_same_session_reconnect_is_asked_about_its_work() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let running = task(&ctx, agent, action).await;
    start(&ctx, running).await;
    let waiting = task(&ctx, agent, action).await;

    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    leases::release_lease(&ctx.db, agent, "c1").await.unwrap();
    let claim = leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c2", Some("S1"), false)
        .await
        .unwrap();

    assert_eq!(claim.inquiries, vec![running]);
    assert!(
        !claim.inquiries.contains(&waiting),
        "an Assign still in redis is not in flight"
    );
    assert!(claim.orphaned.is_empty());
    assert_eq!(state(&ctx, running).await, ("STARTED".into(), false));
}

#[tokio::test]
async fn the_grace_window_ends_the_work_lost_once() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        grace: Duration::from_secs(30),
        ..settings()
    })
    .await
    else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let running = task(&ctx, agent, action).await;
    start(&ctx, running).await;

    // Disconnected ten seconds ago: still inside the grace, it may come back.
    seen(&ctx, agent, false, 10).await;
    reconcile::reconcile_disconnected_agents(&ctx)
        .await
        .unwrap();
    assert_eq!(state(&ctx, running).await, ("STARTED".into(), false));

    // Five minutes: gone. Work without a caller ends LOST too, and sweeping again changes nothing.
    seen(&ctx, agent, false, 300).await;
    reconcile::reconcile_disconnected_agents(&ctx)
        .await
        .unwrap();
    reconcile::reconcile_disconnected_agents(&ctx)
        .await
        .unwrap();
    assert_eq!(state(&ctx, running).await, ("LOST".into(), true));
    let lost = kinds(&ctx, running)
        .await
        .iter()
        .filter(|k| *k == "LOST")
        .count();
    assert_eq!(lost, 1);
}

#[tokio::test]
async fn a_live_agent_keeps_its_work() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let running = task(&ctx, agent, action).await;
    start(&ctx, running).await;
    seen(&ctx, agent, true, 1).await;

    reconcile::reconcile_orphaned_executor_work(&ctx, agent)
        .await
        .unwrap();
    assert_eq!(state(&ctx, running).await, ("STARTED".into(), false));

    seen(&ctx, agent, false, 3600).await;
    reconcile::reconcile_orphaned_executor_work(&ctx, agent)
        .await
        .unwrap();
    assert_eq!(state(&ctx, running).await, ("LOST".into(), true));
}

// -- the stale-agent revoke (test_liveness.py, the reaper pass) --------------------------------

#[tokio::test]
async fn a_stuck_connected_agent_is_revoked_and_its_work_lost() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (stuck, action) = agent(&ctx).await;
    let running = task(&ctx, stuck, action).await;
    start(&ctx, running).await;
    seen(&ctx, stuck, true, 3600).await;
    let (live, live_action) = self::agent(&ctx).await;
    let live_task = task(&ctx, live, live_action).await;
    start(&ctx, live_task).await;
    seen(&ctx, live, true, 1).await;
    sqlx::query("UPDATE facade_agent SET active_connection_id = 'wedged' WHERE id = $1")
        .bind(stuck)
        .execute(&ctx.db)
        .await
        .unwrap();

    reconcile::reconcile_stale_agents(&ctx).await.unwrap();

    assert_eq!(
        lease(&ctx, stuck).await,
        (false, None),
        "revoked and fenced"
    );
    assert_eq!(state(&ctx, running).await, ("LOST".into(), true));
    assert!(lease(&ctx, live).await.0, "a live agent is not touched");
    assert_eq!(state(&ctx, live_task).await, ("STARTED".into(), false));

    // Another backend's sweep finds nothing stale any more.
    assert!(!leases::revoke_lease(&ctx, stuck).await.unwrap());
    reconcile::reconcile_stale_agents(&ctx).await.unwrap();
    assert_eq!(lease(&ctx, stuck).await, (false, None));
}

/// The agent's `(connected, active_connection_id)`.
async fn lease(ctx: &Context, agent: i64) -> (bool, Option<String>) {
    sqlx::query_as("SELECT connected, active_connection_id FROM facade_agent WHERE id = $1")
        .bind(agent)
        .fetch_one(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_displaced_connection_no_longer_holds_the_lease() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, _) = agent(&ctx).await;
    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    assert!(leases::holds_lease(&ctx.db, agent, "c1").await.unwrap());
    assert!(leases::renew_agent_lease(&ctx.db, agent, "c1")
        .await
        .unwrap());

    // The same process reconnects on a new socket: the old one is wedged, not closed.
    let claim = leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c2", Some("S1"), false)
        .await
        .unwrap();
    assert!(claim.claimed);

    assert!(!leases::holds_lease(&ctx.db, agent, "c1").await.unwrap());
    assert!(!leases::renew_agent_lease(&ctx.db, agent, "c1")
        .await
        .unwrap());
    assert!(leases::holds_lease(&ctx.db, agent, "c2").await.unwrap());
    assert!(leases::renew_agent_lease(&ctx.db, agent, "c2")
        .await
        .unwrap());
}

#[tokio::test]
async fn a_revoked_connection_cannot_renew_or_release() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, _) = agent(&ctx).await;
    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    seen(&ctx, agent, true, 3600).await;
    assert!(leases::revoke_lease(&ctx, agent).await.unwrap());
    let last_seen = |agent| {
        let db = ctx.db.clone();
        async move {
            sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
                "SELECT last_seen FROM facade_agent WHERE id = $1",
            )
            .bind(agent)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let before = last_seen(agent).await;

    // The wedged worker resumes: its heartbeat does not resurrect the agent, and its close
    // does not pass for a fresh disconnect.
    assert!(!leases::holds_lease(&ctx.db, agent, "c1").await.unwrap());
    assert!(!leases::renew_agent_lease(&ctx.db, agent, "c1")
        .await
        .unwrap());
    assert!(!leases::release_lease(&ctx.db, agent, "c1").await.unwrap());
    assert_eq!(last_seen(agent).await, before);
    assert_eq!(lease(&ctx, agent).await, (false, None));
}

// -- the pickup watchdog (test_pickup_watchdog.py) ---------------------------------------------

#[tokio::test]
async fn a_socket_agents_assign_is_never_sent_a_second_time() {
    // Its assign is kept until the agent acknowledges it, and the acknowledgement is the
    // pickup: a live agent that has said nothing yet is not sent the task again, and the task
    // is not ended for it. What became of it is the agent's to report and the caller's to ask.
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    seen(&ctx, agent, true, 1).await;
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let task = assignable(&ctx, agent, action, implementation).await;
    backdate(&ctx, task, 10).await;

    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();

    assert_eq!(kinds(&ctx, task).await, Vec::<String>::new());
    assert!(queued(&ctx, agent).await.is_empty(), "nothing was sent");
}

#[tokio::test]
async fn an_assign_that_never_reached_the_agents_stream_ends_lost() {
    // The command follows the task's commit: a task whose assign is not among its agent's
    // commands would wait for ever. One that is there waits as long as it takes.
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    seen(&ctx, agent, true, 1).await;
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let never_pushed = assignable(&ctx, agent, action, implementation).await;
    let waiting = assignable(&ctx, agent, action, implementation).await;
    facade::consumers::agent_queue::push(
        &ctx.db,
        agent,
        &facade::consumers::agent_queue::NewCommand::of(
            serde_json::json!({"type": "ASSIGN", "task": waiting.to_string()}).to_string(),
        ),
    )
    .await
    .unwrap();
    backdate(&ctx, never_pushed, 10).await;
    backdate(&ctx, waiting, 10).await;

    // Not counted: the sweep also ends what other tests left unpicked in the shared database.
    reconcile::reconcile_unreachable_assigns(&ctx, LIMIT)
        .await
        .unwrap();

    assert_eq!(state(&ctx, never_pushed).await, ("LOST".to_owned(), true));
    assert_eq!(kinds(&ctx, waiting).await, Vec::<String>::new());
}

#[tokio::test]
async fn the_watchdog_leaves_picked_up_offline_and_undue_work_alone() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    seen(&ctx, agent, true, 1).await;
    let reported = task(&ctx, agent, action).await;
    sqlx::query("UPDATE facade_task SET picked_up_at = now() WHERE id = $1")
        .bind(reported)
        .execute(&ctx.db)
        .await
        .unwrap();
    backdate(&ctx, reported, 10).await;
    let fresh = task(&ctx, agent, action).await;
    let (offline, offline_action) = self::agent(&ctx).await;
    seen(&ctx, offline, false, 1).await;
    let stranded = task(&ctx, offline, offline_action).await;
    backdate(&ctx, stranded, 10).await;

    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();

    for task in [reported, fresh, stranded] {
        assert_eq!(kinds(&ctx, task).await, Vec::<String>::new(), "task {task}");
    }

    // Disabled, nothing at all is looked at.
    let disabled = context(Settings {
        pickup_deadline: Duration::ZERO,
        ..settings()
    })
    .await
    .unwrap();
    let silent = task(&disabled, agent, action).await;
    backdate(&disabled, silent, 10).await;
    assert_eq!(
        reconcile::reconcile_unpicked_tasks(&disabled, LIMIT)
            .await
            .unwrap(),
        0
    );
    assert_eq!(state(&ctx, silent).await, ("QUEUED".into(), false));
}

#[tokio::test]
async fn an_undeliverable_webhook_task_is_retried_once_then_lost() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    sqlx::query("UPDATE facade_agent SET kind = 'WEBHOOK' WHERE id = $1")
        .bind(agent)
        .execute(&ctx.db)
        .await
        .unwrap();
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let task = assignable(&ctx, agent, action, implementation).await;
    backdate(&ctx, task, 10).await;

    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();
    // Nobody waits for a hook: that it did not take it is recorded a moment later.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (attempts, dispatched_at, done): (i16, Option<chrono::DateTime<chrono::Utc>>, bool) =
        sqlx::query_as(
            "SELECT dispatch_attempts, dispatched_at, is_done FROM facade_task WHERE id = $1",
        )
        .bind(task)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(
        (attempts, dispatched_at, done),
        (2, None, false),
        "the failed handoff never left"
    );

    sqlx::query(
        "UPDATE facade_task SET created_at = created_at - interval '10 seconds' WHERE id = $1",
    )
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();
    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();
    assert_eq!(state(&ctx, task).await, ("LOST".into(), true));
}

#[tokio::test]
async fn a_webhook_agents_redelivery_is_posted_to_its_hook() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    // The hook: every body POSTed to it.
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let app = axum::Router::new().route(
        "/hook",
        axum::routing::post(move |body: String| {
            let sent = sent.clone();
            async move {
                sent.send(body).ok();
                axum::http::StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.ok() });

    let (agent, action) = agent(&ctx).await;
    sqlx::query("UPDATE facade_agent SET kind = 'WEBHOOK', hook_url = $2, hook_url_secret = 's3cret' WHERE id = $1")
        .bind(agent)
        .bind(&hook)
        .execute(&ctx.db)
        .await
        .unwrap();
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let task = assignable(&ctx, agent, action, implementation).await;
    backdate(&ctx, task, 10).await;

    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();

    // The hook also hears the caller's event mirror; the Assign is among what it got.
    let assign = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame: Value = serde_json::from_str(&received.recv().await.unwrap()).unwrap();
            if frame["type"] == "ASSIGN" {
                return frame;
            }
        }
    })
    .await
    .expect("the Assign was posted to the hook");
    assert_eq!(assign["task"], task.to_string());
    assert!(
        assign["id"].is_string(),
        "the frame is enveloped like a live assign"
    );
    let (attempts, dispatched): (i16, bool) = sqlx::query_as(
        "SELECT dispatch_attempts, dispatched_at IS NOT NULL FROM facade_task WHERE id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(
        (attempts, dispatched),
        (2, true),
        "a delivered handoff counts as dispatched"
    );
}

#[tokio::test]
async fn a_hook_that_does_not_answer_holds_nobody_up() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    // It accepts connections, and never says anything.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook = format!("http://{}/hook", listener.local_addr().unwrap());
    let (agent, action) = agent(&ctx).await;
    sqlx::query("UPDATE facade_agent SET kind = 'WEBHOOK', hook_url = $2 WHERE id = $1")
        .bind(agent)
        .bind(&hook)
        .execute(&ctx.db)
        .await
        .unwrap();
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let task = assignable(&ctx, agent, action, implementation).await;
    backdate(&ctx, task, 10).await;

    tokio::time::timeout(
        Duration::from_secs(5),
        reconcile::reconcile_unpicked_tasks(&ctx, LIMIT),
    )
    .await
    .expect("the sweep does not wait for the hook")
    .unwrap();
    drop(listener);
}

// -- expiry (test_pickup_watchdog.py TestExpiry) -----------------------------------------------

#[tokio::test]
async fn undelivered_work_of_a_gone_agent_expires_lost_unstarted() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    seen(&ctx, agent, false, 3600).await;
    let expired = task(&ctx, agent, action).await;
    backdate(&ctx, expired, 10).await;
    let recent = task(&ctx, agent, action).await;

    reconcile::expire_disconnected_tasks(&ctx, LIMIT)
        .await
        .unwrap();

    assert_eq!(state(&ctx, expired).await, ("LOST".into(), true));
    let (message, value) = event(&ctx, expired, "LOST").await;
    assert_eq!(
        message.as_deref(),
        Some("The agent never came back to pick this task up.")
    );
    assert_eq!(value.unwrap()["started"], json!(false));
    assert_eq!(state(&ctx, recent).await, ("QUEUED".into(), false));
}

// -- workflow resume (test_workflow_resume.py) -------------------------------------------------

/// A running workflow: it started, recorded the clock at step 2, and made a call at step 3.
async fn workflow(ctx: &Context, code_hash: &str) -> (i64, i64) {
    let (agent, action) = agent(ctx).await;
    let implementation = implementation(ctx, agent, action, "WORKFLOW").await;
    let task = assignable(ctx, agent, action, implementation).await;
    sqlx::query("UPDATE facade_task SET code_hash = $2 WHERE id = $1")
        .bind(task)
        .bind(code_hash)
        .execute(&ctx.db)
        .await
        .unwrap();
    start(ctx, task).await;
    sqlx::query(
        "INSERT INTO facade_taskevent (task_id, kind, created_at, step, effect, key, value)
         VALUES ($1, 'EFFECT', now(), 2, 'NOW', 'NOW:1', '1790000000.5')",
    )
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();
    let child = self::task(ctx, agent, action).await;
    sqlx::query(
        "UPDATE facade_task SET parent_id = $2, parent_step = 3, call_key = '7:3f2b6a9c:1' WHERE id = $1",
    )
    .bind(child)
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();
    (agent, task)
}

/// The agent's process dies and a new one takes the agent over.
async fn take_over(ctx: &Context, agent: i64) {
    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    leases::release_lease(&ctx.db, agent, "c1").await.unwrap();
    let claim = leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c2", Some("S2"), false)
        .await
        .unwrap();
    reconcile::fail_and_cascade_inflight(ctx, &claim.orphaned)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_workflow_whose_agent_dies_is_sent_again_with_its_journal() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        grace: Duration::from_secs(30),
        ..settings()
    })
    .await
    else {
        return;
    };
    let (agent, task) = workflow(&ctx, "h1").await;

    take_over(&ctx, agent).await;

    let (kind, done, picked_up, resumes, attempts): (String, bool, bool, i32, i16) = sqlx::query_as(
        "SELECT latest_event_kind, is_done, picked_up_at IS NOT NULL, resumes, dispatch_attempts
           FROM facade_task WHERE id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(
        (kind.as_str(), done, picked_up, resumes, attempts),
        ("QUEUED", false, false, 1, 1)
    );
    assert_eq!(
        event(&ctx, task, "QUEUED").await.0.as_deref(),
        Some("Its agent died: the workflow is sent again, to resume from what it recorded.")
    );
    let frames = queued(&ctx, agent).await;
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["task"], task.to_string());
    assert_eq!(
        frames[0]["resume"],
        json!({
            "last_step": 3,
            "effects": [{"key": "NOW:1", "effect": "NOW", "value": 1790000000.5}],
            "calls": ["7:3f2b6a9c:1"],
            "code_changed": false,
        }),
        "the call's step counts too, and its key is listed"
    );

    // ...and the new process dies too, before it picks the workflow up: it did start once.
    leases::release_lease(&ctx.db, agent, "c2").await.unwrap();
    backdate(&ctx, task, 10).await;
    reconcile::expire_disconnected_tasks(&ctx, LIMIT)
        .await
        .unwrap();
    let (_, value) = event(&ctx, task, "LOST").await;
    assert_eq!(value.unwrap()["started"], json!(true));
}

#[tokio::test]
async fn a_workflow_is_resumed_onto_changed_code_but_not_too_often() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        grace: Duration::from_secs(30),
        ..settings()
    })
    .await
    else {
        return;
    };
    let (agent, changed) = workflow(&ctx, "h0").await;
    take_over(&ctx, agent).await;
    // Resumed all the same: the agent refuses a run that takes another path, and is told.
    assert_eq!(state(&ctx, changed).await, ("QUEUED".into(), false));
    assert_eq!(
        queued(&ctx, agent).await[0]["resume"]["code_changed"],
        json!(true)
    );

    let (agent, tired) = workflow(&ctx, "h1").await;
    sqlx::query("UPDATE facade_task SET resumes = $2 WHERE id = $1")
        .bind(tired)
        .bind(reconcile::MAX_RESUMES)
        .execute(&ctx.db)
        .await
        .unwrap();
    take_over(&ctx, agent).await;
    assert_eq!(
        event(&ctx, tired, "LOST").await.0.as_deref(),
        Some("Sent again 3 times, and its agent died each time.")
    );
    assert!(queued(&ctx, agent).await.is_empty());
}

/// Its caller's word is enough: the action declares nothing about being run twice.
#[tokio::test]
async fn a_plain_task_its_caller_lets_restart_is_run_again_from_the_start() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        grace: Duration::from_secs(30),
        ..settings()
    })
    .await
    else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let task = assignable(&ctx, agent, action, implementation).await;
    sqlx::query("UPDATE facade_task SET on_lost = 'RESTART' WHERE id = $1")
        .bind(task)
        .execute(&ctx.db)
        .await
        .unwrap();
    start(&ctx, task).await;

    take_over(&ctx, agent).await;

    assert_eq!(state(&ctx, task).await, ("QUEUED".into(), false));
    let frames = queued(&ctx, agent).await;
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["task"], task.to_string());
    assert!(frames[0]["resume"].is_null());
}

// -- control escalation (test_auto_interrupt.py) -----------------------------------------------

/// A running task with an unconfirmed `instruct` whose deadline passed `seconds_ago`.
async fn instructed(ctx: &Context, instruct: &str, seconds_ago: i64) -> (i64, i64) {
    let (agent, action) = agent(ctx).await;
    // Live: a deadline measures an agent that has the command, not one that is away.
    seen(ctx, agent, true, 1).await;
    let task = task(ctx, agent, action).await;
    start(ctx, task).await;
    sqlx::query(
        "UPDATE facade_task SET latest_instruct_kind = $2,
                interrupt_at = now() - make_interval(secs => $3) WHERE id = $1",
    )
    .bind(task)
    .bind(instruct)
    .bind(seconds_ago as f64)
    .execute(&ctx.db)
    .await
    .unwrap();
    (agent, task)
}

#[tokio::test]
async fn an_unconfirmed_cancel_escalates_then_the_interrupt_is_finalized() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, task) = instructed(&ctx, "CANCEL", 1).await;
    let (_, not_due) = instructed(&ctx, "CANCEL", -60).await;

    reconcile::escalate_due_controls(&ctx, LIMIT).await.unwrap();

    assert_eq!(kinds(&ctx, task).await, vec!["STARTED", "INTERRUPTING"]);
    assert_eq!(
        state(&ctx, task).await,
        ("STARTED".into(), false),
        "a request moves no kind"
    );
    let (instruct, rearmed): (String, bool) = sqlx::query_as(
        "SELECT latest_instruct_kind, interrupt_at > now() FROM facade_task WHERE id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(
        (instruct.as_str(), rearmed),
        ("INTERRUPT", true),
        "the deadline is armed again"
    );
    let instructs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM facade_taskinstruct WHERE task_id = $1 AND kind = 'INTERRUPT'",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(instructs, 1);
    // Every frame the control backend queues carries its own id, as Python's do.
    let frames: Vec<Value> = queued(&ctx, agent)
        .await
        .into_iter()
        .map(|mut frame| {
            frame.as_object_mut().unwrap().remove("id");
            frame
        })
        .collect();
    assert_eq!(
        frames,
        vec![json!({"type": "INTERRUPT", "task": task.to_string()})]
    );
    assert_eq!(kinds(&ctx, not_due).await, vec!["STARTED"], "not due yet");

    // The interrupt is never confirmed either: the server stops waiting.
    sqlx::query("UPDATE facade_task SET interrupt_at = now() - interval '1 second' WHERE id = $1")
        .bind(task)
        .execute(&ctx.db)
        .await
        .unwrap();
    reconcile::escalate_due_controls(&ctx, LIMIT).await.unwrap();
    assert_eq!(state(&ctx, task).await, ("INTERRUPTED".into(), true));
    assert_eq!(
        event(&ctx, task, "INTERRUPTED").await.0.as_deref(),
        Some("Interrupt was never confirmed by the agent — finalized by the server.")
    );
    let cleared: bool =
        sqlx::query_scalar("SELECT interrupt_at IS NULL FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert!(cleared);
}

#[tokio::test]
async fn concurrent_escalations_interrupt_once_and_terminal_work_never() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (_, task) = instructed(&ctx, "CANCEL", 1).await;
    let (_, done) = instructed(&ctx, "CANCEL", 1).await;
    sqlx::query(
        "UPDATE facade_task SET is_done = true, latest_event_kind = 'CANCELLED' WHERE id = $1",
    )
    .bind(done)
    .execute(&ctx.db)
    .await
    .unwrap();

    let sweeps = (0..4).map(|_| {
        let ctx = ctx.clone();
        tokio::spawn(async move { reconcile::escalate_due_controls(&ctx, LIMIT).await })
    });
    for sweep in sweeps {
        sweep.await.unwrap().unwrap();
    }

    let interrupting = kinds(&ctx, task)
        .await
        .iter()
        .filter(|k| *k == "INTERRUPTING")
        .count();
    assert_eq!(interrupting, 1);
    assert_eq!(kinds(&ctx, done).await, vec!["STARTED"]);

    reconcile::escalate_to_interrupt(&ctx, done).await.unwrap();
    assert_eq!(
        kinds(&ctx, done).await,
        vec!["STARTED"],
        "a no-op once terminal"
    );
}

// -- delayed tasks (test_delayed_tasks.py) -----------------------------------------------------

/// A delayed task, never handed over, due in `seconds` (negative: already due).
async fn delayed(
    ctx: &Context,
    agent: i64,
    action: i64,
    implementation: Option<i64>,
    seconds: i64,
) -> i64 {
    let task = match implementation {
        Some(implementation) => assignable(ctx, agent, action, implementation).await,
        None => task(ctx, agent, action).await,
    };
    sqlx::query(
        "UPDATE facade_task SET not_before = now() + make_interval(secs => $2), dispatch_attempts = 0,
                dispatched_at = NULL, created_at = now() - interval '1 hour' WHERE id = $1",
    )
    .bind(task)
    .bind(seconds as f64)
    .execute(&ctx.db)
    .await
    .unwrap();
    task
}

#[tokio::test]
async fn a_delayed_task_is_held_back_until_due_then_dispatched_once() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    seen(&ctx, agent, true, 1).await;
    let implementation = implementation(&ctx, agent, action, "PLAIN").await;
    let task = delayed(&ctx, agent, action, Some(implementation), 60).await;

    // Waiting, not undelivered: every other sweep steps over it.
    reconcile::dispatch_due_tasks(&ctx, LIMIT).await.unwrap();
    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();
    seen(&ctx, agent, false, 3600).await;
    reconcile::expire_disconnected_tasks(&ctx, LIMIT)
        .await
        .unwrap();
    assert_eq!(state(&ctx, task).await, ("QUEUED".into(), false));
    assert!(queued(&ctx, agent).await.is_empty());

    sqlx::query("UPDATE facade_task SET not_before = now() - interval '1 second' WHERE id = $1")
        .bind(task)
        .execute(&ctx.db)
        .await
        .unwrap();
    let sweeps = (0..4).map(|_| {
        let ctx = ctx.clone();
        tokio::spawn(async move { reconcile::dispatch_due_tasks(&ctx, LIMIT).await })
    });
    for sweep in sweeps {
        sweep.await.unwrap().unwrap();
    }

    let (attempts, dispatched): (i16, bool) = sqlx::query_as(
        "SELECT dispatch_attempts, dispatched_at IS NOT NULL FROM facade_task WHERE id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!((attempts, dispatched), (1, true));
    let frames = queued(&ctx, agent).await;
    assert_eq!(frames.len(), 1, "two backends racing dispatch it once");
    assert_eq!(frames[0]["task"], task.to_string());
}

#[tokio::test]
async fn a_due_task_whose_assign_cannot_be_built_is_critical() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let task = delayed(&ctx, agent, action, None, -1).await;

    reconcile::dispatch_due_tasks(&ctx, LIMIT).await.unwrap();

    assert_eq!(state(&ctx, task).await, ("CRITICAL".into(), true));
    assert_eq!(
        event(&ctx, task, "CRITICAL").await.0.as_deref(),
        Some("Due, but the Assign could not be built (no caller identity, or the provenance policy refused).")
    );
}

// -- the reaper (test_pickup_watchdog.py TestReaperPass) ---------------------------------------

/// The reaper last looked after the agents `seconds_ago`.
async fn beat(ctx: &Context, seconds_ago: i64) {
    sqlx::query(
        "INSERT INTO facade_sweepbeat (name, at) VALUES ('agents', now() - make_interval(secs => $1))
         ON CONFLICT (name) DO UPDATE SET at = EXCLUDED.at",
    )
    .bind(seconds_ago as f64)
    .execute(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_outage_of_takts_own_is_not_held_against_the_agents() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        grace: Duration::from_secs(30),
        ..settings()
    })
    .await
    else {
        return;
    };
    let (connected, action) = agent(&ctx).await;
    let connected_task = task(&ctx, connected, action).await;
    start(&ctx, connected_task).await;
    seen(&ctx, connected, true, 300).await;
    let (away, action) = self::agent(&ctx).await;
    let away_task = task(&ctx, away, action).await;
    start(&ctx, away_task).await;
    seen(&ctx, away, false, 300).await;

    beat(&ctx, 300).await;
    assert!(reaper::run_sweeps(&ctx).await);
    assert_eq!(state(&ctx, connected_task).await, ("STARTED".into(), false));
    assert_eq!(state(&ctx, away_task).await, ("STARTED".into(), false));

    // They did not come back in the time they were given.
    seen(&ctx, connected, true, 300).await;
    seen(&ctx, away, false, 300).await;
    assert!(reaper::run_sweeps(&ctx).await);
    assert_eq!(state(&ctx, connected_task).await, ("LOST".into(), true));
    assert_eq!(state(&ctx, away_task).await, ("LOST".into(), true));
}

#[tokio::test]
async fn an_end_whose_second_half_is_missing_is_finished() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let lower = implementation(&ctx, agent, action, "PLAIN").await;
    // An agent has one implementation per interface.
    sqlx::query("UPDATE facade_implementation SET interface = 'wrapped' WHERE id = $1")
        .bind(lower)
        .execute(&ctx.db)
        .await
        .unwrap();
    let (_, other) = self::agent(&ctx).await;
    let higher = implementation(&ctx, agent, other, "PLAIN").await;
    sqlx::query("UPDATE facade_implementation SET higher_order_for_id = $2 WHERE id = $1")
        .bind(higher)
        .bind(lower)
        .execute(&ctx.db)
        .await
        .unwrap();
    let wrapper = assignable(&ctx, agent, action, higher).await;
    let child = assignable(&ctx, agent, action, lower).await;
    let held = task(&ctx, agent, action).await;
    // As a backend leaves them that dies right after the child's end, or the wrapper's.
    sqlx::query(
        "UPDATE facade_task SET parent_id = $2, is_higher_order_child = true, is_done = true,
                latest_event_kind = 'FAILED', finished_at = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(child)
    .bind(wrapper)
    .execute(&ctx.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO facade_taskevent (task_id, kind, message, created_at) VALUES ($1, 'FAILED', 'why', now())")
        .bind(child)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE facade_task SET parent_id = $2, latest_event_kind = 'HELD', dispatch_attempts = 0,
                dispatched_at = NULL WHERE id = $1",
    )
    .bind(held)
    .bind(child)
    .execute(&ctx.db)
    .await
    .unwrap();

    reconcile::finish_ends(&ctx, LIMIT).await.unwrap();

    assert_eq!(state(&ctx, wrapper).await, ("FAILED".into(), true));
    assert_eq!(
        event(&ctx, wrapper, "FAILED").await.0.as_deref(),
        Some("why")
    );
    assert_eq!(state(&ctx, held).await, ("CANCELLED".into(), true));
}

#[tokio::test]
async fn one_reaper_pass_heals_a_crashed_backends_leftovers() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        grace: Duration::from_millis(50),
        disconnected_expiry: Duration::from_secs(3600),
        ..settings()
    })
    .await
    else {
        return;
    };
    // One agent is stuck connected with a long-expired lease...
    let (stuck, action) = agent(&ctx).await;
    let stuck_task = task(&ctx, stuck, action).await;
    start(&ctx, stuck_task).await;
    seen(&ctx, stuck, true, 3600).await;
    // ...another disconnected cleanly, but the process holding its grace window is gone.
    let (graced, action) = self::agent(&ctx).await;
    let graced_task = task(&ctx, graced, action).await;
    start(&ctx, graced_task).await;
    seen(&ctx, graced, false, 300).await;

    // takt itself was there all along: the absence is the agents'.
    beat(&ctx, 1).await;
    assert!(reaper::run_sweeps(&ctx).await, "a correct clock sweeps");

    assert_eq!(state(&ctx, stuck_task).await, ("LOST".into(), true));
    assert_eq!(state(&ctx, graced_task).await, ("LOST".into(), true));
    let connected: bool = sqlx::query_scalar("SELECT connected FROM facade_agent WHERE id = $1")
        .bind(stuck)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert!(!connected);

    reaper::run_sweeps(&ctx).await; // idempotent: a second backend's pass changes nothing
    let lost = kinds(&ctx, graced_task)
        .await
        .iter()
        .filter(|k| *k == "LOST")
        .count();
    assert_eq!(lost, 1);
}

#[tokio::test]
async fn the_tick_token_lets_one_reaper_sweep_per_tick() {
    let _serial = serial().await;
    let Some(ctx) = context(Settings {
        redis_key_prefix: format!("sweeps-test-{}", uuid::Uuid::new_v4().simple()),
        sweep_interval: Duration::from_millis(250),
        ..settings()
    })
    .await
    else {
        return;
    };
    assert!(reaper::take_tick_token(&ctx).await);
    assert!(
        !reaper::take_tick_token(&ctx).await,
        "held for most of the interval"
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        reaper::take_tick_token(&ctx).await,
        "and free again after it"
    );

    let skew = clock::check_skew(&ctx.db).await.expect("measurable");
    assert!(skew.abs() < clock::max_skew_seconds(&ctx.settings));
}

#[tokio::test]
async fn an_escalated_cancel_of_unpicked_work_is_settled_by_the_watchdog() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    seen(&ctx, agent, true, 1).await;
    let task = task(&ctx, agent, action).await;
    sqlx::query(
        "UPDATE facade_task SET latest_instruct_kind = 'CANCEL',
                interrupt_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();

    reconcile::escalate_due_controls(&ctx, LIMIT).await.unwrap();
    assert_eq!(
        state(&ctx, task).await,
        ("QUEUED".into(), false),
        "still undelivered"
    );

    // A socket agent has no pickup watchdog: its assign and the interrupt behind it are kept
    // until the agent acknowledges them, and it is the agent that then ends the task.
    backdate(&ctx, task, 10).await;
    reconcile::reconcile_unpicked_tasks(&ctx, LIMIT)
        .await
        .unwrap();
    assert_eq!(state(&ctx, task).await, ("QUEUED".into(), false));
}

async fn live_implementations(ctx: &Context, action: i64) -> (i32, bool) {
    sqlx::query_as("SELECT live_implementations, assignable FROM facade_action WHERE id = $1")
        .bind(action)
        .fetch_one(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_reaper_counts_what_the_lease_changed() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    implementation(&ctx, agent, action, "PLAIN").await;
    reaper::run_sweep(&ctx, "live implementations")
        .await
        .unwrap();
    assert_eq!(live_implementations(&ctx, action).await, (0, false));

    // The claim marks the agent's actions; the sweep (or a notice) recomputes them.
    leases::on_agent_connected(&ctx.db, &ctx.settings, agent, "c1", Some("S1"), false)
        .await
        .unwrap();
    assert_eq!(live_implementations(&ctx, action).await, (0, false));
    reaper::run_sweep(&ctx, "live implementations")
        .await
        .unwrap();
    assert_eq!(live_implementations(&ctx, action).await, (1, true));

    leases::release_lease(&ctx.db, agent, "c1").await.unwrap();
    reaper::run_sweep(&ctx, "live implementations")
        .await
        .unwrap();
    assert_eq!(live_implementations(&ctx, action).await, (0, false));
}

// -- how long a shelved value lives -----------------------------------------------------------

async fn shelved(ctx: &Context, agent: i64, task: i64) -> String {
    let reference = uuid::Uuid::new_v4().simple().to_string();
    let by = facade::registration::ShelvedBy::Agent {
        task: Some(&task.to_string()),
    };
    facade::registration::shelve(&ctx.db, agent, "@test/frame", &reference, None, None, by)
        .await
        .unwrap();
    reference
}

async fn end(ctx: &Context, task: i64) {
    use facade::persist::transitions::{claim, Claim};
    let ended = Claim {
        mark_done: true,
        by_agent: true,
        ..Claim::to("COMPLETED")
    };
    assert!(claim(ctx, task, ended).await.unwrap());
}

/// What the agent was told to collect, all in all.
async fn collected(ctx: &Context, agent: i64) -> Vec<String> {
    queued(ctx, agent)
        .await
        .iter()
        .filter(|frame| frame["type"] == "COLLECT")
        .flat_map(|frame| frame["drawers"].as_array().unwrap().clone())
        .map(|drawer| drawer.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_shelved_value_goes_with_the_run_it_was_made_in() {
    let _serial = serial().await;
    let Some(ctx) = context(settings()).await else {
        return;
    };
    let (agent, action) = agent(&ctx).await;
    let run = task(&ctx, agent, action).await;
    let making = task(&ctx, agent, action).await;
    let other = task(&ctx, agent, action).await;
    sqlx::query("UPDATE facade_task SET root_id = $2, parent_id = $2 WHERE id = $1")
        .bind(making)
        .bind(run)
        .execute(&ctx.db)
        .await
        .unwrap();
    let frame = shelved(&ctx, agent, making).await;
    let early = shelved(&ctx, agent, making).await;
    let foreign = shelved(&ctx, agent, other).await;

    // The task that made it is over, its run is not.
    end(&ctx, making).await;
    assert!(collected(&ctx, agent).await.is_empty());

    let named = [early.clone(), foreign];
    facade::drawers::collect_from_run(&ctx, agent, &run.to_string(), &named)
        .await
        .unwrap();
    assert_eq!(
        collected(&ctx, agent).await,
        std::slice::from_ref(&early),
        "its own only"
    );
    facade::registration::unshelve(&ctx.db, agent, &early)
        .await
        .unwrap();

    end(&ctx, run).await;
    assert_eq!(collected(&ctx, agent).await, [early.clone(), frame.clone()]);
    facade::registration::unshelve(&ctx.db, agent, &frame)
        .await
        .unwrap();

    let late = shelved(&ctx, agent, making).await;
    assert_eq!(collected(&ctx, agent).await, [early, frame, late]);
}
