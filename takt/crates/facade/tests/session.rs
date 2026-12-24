//! Caller sessions over a real socket (docs/session-protocol.md): following a task, a resume
//! that replays exactly what was missed, the gap fill, scoping, calls and their memory, and
//! the dead man switch. Needs `TAKT_TEST_DATABASE_URL` and `TAKT_TEST_REDIS_URL`
//! (`eval "$(scripts/test-db.sh)"`); skipped without them.

use std::sync::Arc;
use std::time::Duration;

use authentikate::base_models::StaticToken;
use axum::extract::{State, WebSocketUpgrade};
use axum::response::Response;
use axum::routing::get;
use facade::caller_context::CallerContext;
use facade::consumers::connections::Connections;
use facade::message_router::route;
use facade::messages::AgentFrame;
use facade::persist::transitions::{self, NewEvent};
use facade::settings::Settings;
use facade::Context;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Who the tests are: one organization; a reader-and-caller, a reader only, and a stranger.
struct Tokens {
    unique: String,
}

impl Tokens {
    fn new() -> Self {
        Self {
            unique: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
    fn caller(&self) -> String {
        format!("caller-{}", self.unique)
    }
    fn reader(&self) -> String {
        format!("reader-{}", self.unique)
    }
    fn stranger(&self) -> String {
        format!("stranger-{}", self.unique)
    }
    fn agent(&self) -> String {
        format!("agent-{}", self.unique)
    }
    fn admin(&self) -> String {
        format!("admin-{}", self.unique)
    }
    fn spec(&self, who: &str, org: &str, scope: &str) -> Value {
        json!({
            "sub": format!("{who}-{}", self.unique), "iss": "session-tests",
            "org": format!("{org}-{}", self.unique), "client_id": format!("c-{who}-{}", self.unique),
            "client_app": format!("a-{who}-{}", self.unique), "client_release": "1",
            "scope": scope, "roles": ["rekuest_editor"],
        })
    }
    fn settings(&self) -> Value {
        json!({
            "audience": "rekuest",
            "static_tokens": {
                self.caller(): self.spec("caller", "o", "rekuest_read rekuest_root_call"),
                self.reader(): self.spec("reader", "o", "rekuest_read"),
                self.stranger(): self.spec("stranger", "elsewhere", "rekuest_read rekuest_root_call"),
                self.agent(): self.spec("agent", "o", "rekuest_agent"),
                self.admin(): {
                    "sub": format!("admin-{}", self.unique), "iss": "session-tests",
                    "org": format!("o-{}", self.unique), "client_id": format!("c-admin-{}", self.unique),
                    "client_app": format!("a-admin-{}", self.unique), "client_release": "1",
                    "scope": "openid rekuest_all", "roles": ["rekuest_admin"],
                },
            }
        })
    }
}

async fn context(tokens: &Tokens) -> Option<Context> {
    let db_url = std::env::var("TAKT_TEST_DATABASE_URL").ok()?;
    let redis_url = std::env::var("TAKT_TEST_REDIS_URL").ok()?;
    let db = sqlx::PgPool::connect(&db_url)
        .await
        .expect("the test database answers");
    let redis_client = redis::Client::open(redis_url).unwrap();
    let redis = redis::aio::ConnectionManager::new(redis_client.clone())
        .await
        .unwrap();
    let auth = authentikate::AuthentikateSettings::prepare(&tokens.settings(), true).unwrap();
    let channel_layer = kante::ChannelLayer::new(
        redis_client.clone(),
        kante::ChannelLayerConfig {
            prefix: "rekuest".into(),
            ..kante::ChannelLayerConfig::default()
        },
    )
    .await
    .unwrap();
    let mut settings = Settings::default();
    settings.session.watch_check = Duration::from_millis(300);
    settings.session.idle_timeout = Duration::from_secs(2);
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

/// takt's `/session`, on a port of its own.
async fn serve(ctx: &Context) -> String {
    async fn socket(State(ctx): State<Context>, upgrade: WebSocketUpgrade) -> Response {
        upgrade.on_upgrade(move |socket| facade::session::serve(ctx, socket))
    }
    let router = axum::Router::new()
        .route("/session", get(socket))
        .with_state(ctx.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    format!("ws://{address}/session")
}

async fn connect(url: &str) -> Socket {
    tokio_tungstenite::connect_async(url).await.unwrap().0
}

async fn send(socket: &mut Socket, frame: Value) {
    socket
        .send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
}

/// The next frame that is not a PONG.
async fn recv(socket: &mut Socket) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("a frame within 5 s")
            .expect("the socket is open")
            .unwrap();
        if let Message::Text(text) = message {
            let frame: Value = serde_json::from_str(&text).unwrap();
            if frame["type"] != "PONG" {
                return frame;
            }
        }
    }
}

async fn hello(socket: &mut Socket, token: &str, session: Option<&str>, last_pos: u64) -> Value {
    send(
        socket,
        json!({"type": "HELLO", "token": token, "session": session, "last_pos": last_pos,
               "client_info": {"app": "tests"}}),
    )
    .await;
    let welcome = recv(socket).await;
    assert_eq!(welcome["type"], "WELCOME", "{welcome}");
    welcome
}

/// An agent of the tests' organization, and an action.
async fn agent(ctx: &Context, tokens: &Tokens) -> (i64, i64) {
    let spec: StaticToken =
        serde_json::from_value(tokens.spec("agent", "o", "rekuest_agent")).unwrap();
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
    .bind(format!("act-{}", uuid::Uuid::new_v4().simple()))
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    (agent, action)
}

/// The caller a token's session acts as.
async fn caller_of(ctx: &Context, tokens: &Tokens, who: &str) -> i64 {
    let spec: StaticToken =
        serde_json::from_value(tokens.spec(who, "o", "rekuest_read rekuest_root_call")).unwrap();
    let token = spec.to_token(chrono::Utc::now(), "raw");
    let identity = authentikate::expand::expand_token_context(&ctx.db, &token)
        .await
        .unwrap();
    let principal = CallerContext::load(
        &ctx.db,
        identity.user,
        identity.client,
        Some(identity.organization),
        vec![],
    )
    .await
    .unwrap();
    facade::backend::get_caller_for_context(&ctx.db, &principal)
        .await
        .unwrap()
}

async fn task(ctx: &Context, agent: i64, action: i64, caller: Option<i64>) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO facade_task (acted_on, ephemeral, reference, resumes, capture, is_higher_order_child,
                                  latest_event_kind, latest_instruct_kind, is_done, created_at,
                                  updated_at, revision, step, dispatch_attempts, trigger_depth, action_id, agent_id,
                                  dispatched_at, caller_id)
         VALUES ('{}', false, $3, 0, false, false, 'QUEUED', 'ASSIGN', false, now(), now(), 0, false, 1, 0,
                 $2, $1, now(), $4)
         RETURNING id",
    )
    .bind(agent)
    .bind(action)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(caller)
    .fetch_one(&ctx.db)
    .await
    .unwrap()
}

/// An agent reports on its task, as over its own socket.
async fn report(ctx: &Context, agent: i64, body: Value) {
    let mut body = body;
    body.as_object_mut()
        .unwrap()
        .entry("id")
        .or_insert_with(|| json!(uuid::Uuid::new_v4().to_string()));
    let frame: AgentFrame = serde_json::from_value(body).unwrap();
    route(ctx, agent, &frame, None).await.unwrap();
}

fn seqs(frames: &[Value]) -> Vec<i64> {
    frames
        .iter()
        .map(|frame| frame["item"]["task_seq"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn a_followed_task_resumes_with_exactly_what_was_missed() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let task = task(&ctx, agent, action, None).await;
    let t = task.to_string();

    let mut socket = connect(&url).await;
    let welcome = hello(&mut socket, &tokens.caller(), None, 0).await;
    assert_eq!(welcome["resumed"], false);
    let session = welcome["session"].as_str().unwrap().to_owned();

    send(
        &mut socket,
        json!({"type": "WATCH", "topic": format!("task:{t}")}),
    )
    .await;
    let snapshot = recv(&mut socket).await;
    assert_eq!(
        (snapshot["type"].as_str(), snapshot["reason"].as_str()),
        (Some("RESYNC"), Some("new"))
    );
    assert_eq!(snapshot["snapshot"]["task"]["id"], t);
    assert_eq!(snapshot["snapshot"]["task_seq"], 0);

    report(&ctx, agent, json!({"type": "STARTED", "task": t})).await;
    report(
        &ctx,
        agent,
        json!({"type": "LOG", "task": t, "message": "one", "level": "INFO"}),
    )
    .await;
    let live = vec![recv(&mut socket).await, recv(&mut socket).await];
    assert_eq!(seqs(&live), vec![1, 2]);
    let last = live[1]["pos"].as_u64().unwrap();
    // The window says how far it got, then goes away.
    send(&mut socket, json!({"type": "PING", "pos": last})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    socket.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Recorded while nobody watched.
    report(
        &ctx,
        agent,
        json!({"type": "YIELD", "task": t, "returns": {"n": 1}}),
    )
    .await;
    report(&ctx, agent, json!({"type": "COMPLETED", "task": t})).await;

    let mut socket = connect(&url).await;
    let welcome = hello(&mut socket, &tokens.caller(), Some(&session), last).await;
    assert_eq!(welcome["resumed"], true);
    assert_eq!(welcome["session"], session);
    let replayed = vec![recv(&mut socket).await, recv(&mut socket).await];
    assert!(replayed.iter().all(|frame| frame["type"] == "DATA"));
    assert_eq!(seqs(&replayed), vec![3, 4]);
    assert!(replayed[0]["pos"].as_u64().unwrap() > last);
    assert_eq!(replayed[1]["item"]["kind"], "COMPLETED");
}

#[tokio::test]
async fn an_event_whose_broadcast_was_lost_is_sent_before_the_next() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let task = task(&ctx, agent, action, None).await;
    let t = task.to_string();

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    send(
        &mut socket,
        json!({"type": "WATCH", "topic": format!("task:{t}")}),
    )
    .await;
    assert_eq!(recv(&mut socket).await["type"], "RESYNC");

    // Recorded, but its broadcast never went out.
    let silent = NewEvent::default().with_message(Some("silent".into()));
    transitions::insert_event(&ctx.db, task, "LOG", &silent)
        .await
        .unwrap();
    report(
        &ctx,
        agent,
        json!({"type": "LOG", "task": t, "message": "loud", "level": "INFO"}),
    )
    .await;

    let frames = vec![recv(&mut socket).await, recv(&mut socket).await];
    assert_eq!(seqs(&frames), vec![1, 2]);
    assert_eq!(frames[0]["item"]["message"], "silent");
    assert_eq!(frames[1]["item"]["message"], "loud");
}

#[tokio::test]
async fn a_quiet_task_is_checked_for_what_the_feed_lost() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let task = task(&ctx, agent, action, None).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    send(
        &mut socket,
        json!({"type": "WATCH", "topic": format!("task:{task}")}),
    )
    .await;
    assert_eq!(recv(&mut socket).await["type"], "RESYNC");

    // The last event, and its broadcast lost: nothing follows to reveal the gap.
    let last = NewEvent::default().with_message(Some("the end".into()));
    transitions::insert_event(&ctx.db, task, "LOG", &last)
        .await
        .unwrap();
    let found = recv(&mut socket).await;
    assert_eq!(found["item"]["message"], "the end");
}

#[tokio::test]
async fn a_session_sees_only_its_organization() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let task = task(&ctx, agent, action, None).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.stranger(), None, 0).await;
    send(
        &mut socket,
        json!({"type": "WATCH", "topic": format!("task:{task}")}),
    )
    .await;
    let refused = recv(&mut socket).await;
    assert_eq!(refused["type"], "REFUSED");
    assert_eq!(refused["topic"], format!("task:{task}"));
    assert_eq!(
        refused["error"],
        format!("No Task {task} in this organization.")
    );

    // A token the server does not know never gets a session.
    let mut socket = connect(&url).await;
    send(&mut socket, json!({"type": "HELLO", "token": "nobody"})).await;
    let closed = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap();
    match closed {
        Some(Ok(Message::Close(Some(frame)))) => assert_eq!(u16::from(frame.code), 4401),
        other => panic!("expected a 4401 close, got {other:?}"),
    }
}

#[tokio::test]
async fn calls_need_their_scope_and_are_answered_once() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let caller = caller_of(&ctx, &tokens, "caller").await;
    let task = task(&ctx, agent, action, Some(caller)).await;

    let mut reader = connect(&url).await;
    hello(&mut reader, &tokens.reader(), None, 0).await;
    send(
        &mut reader,
        json!({"type": "DEADMAN", "request": "r1", "task": task.to_string(), "seconds": 60}),
    )
    .await;
    let refused = recv(&mut reader).await;
    assert_eq!(
        (refused["type"].as_str(), refused["request"].as_str()),
        (Some("REFUSED"), Some("r1"))
    );

    let mut socket = connect(&url).await;
    let welcome = hello(&mut socket, &tokens.caller(), None, 0).await;
    let session = welcome["session"].as_str().unwrap().to_owned();
    let arm =
        json!({"type": "DEADMAN", "request": "arm-1", "task": task.to_string(), "seconds": 60});
    send(&mut socket, arm.clone()).await;
    let first = recv(&mut socket).await;
    assert_eq!(first["type"], "ACCEPTED", "{first}");
    let armed: (Option<i32>, Option<String>) =
        sqlx::query_as("SELECT deadman_seconds, deadman_session_id FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(armed, (Some(60), Some(session)));

    // Sent again (after a reconnect, say): the same answer, applied once.
    sqlx::query("UPDATE facade_task SET deadman_seconds = NULL WHERE id = $1")
        .bind(task)
        .execute(&ctx.db)
        .await
        .unwrap();
    send(&mut socket, arm).await;
    let again = recv(&mut socket).await;
    assert_eq!(again["request"], first["request"]);
    assert_eq!(again["result"], first["result"]);
    let seconds: Option<i32> =
        sqlx::query_scalar("SELECT deadman_seconds FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(seconds, None, "the resend was not applied again");
}

#[tokio::test]
async fn the_dead_man_switch_fires_on_absence_but_not_after_an_outage() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let caller = caller_of(&ctx, &tokens, "caller").await;
    let watched = task(&ctx, agent, action, Some(caller)).await;
    let other = task(&ctx, agent, action, Some(caller)).await;

    let mut socket = connect(&url).await;
    let session = hello(&mut socket, &tokens.caller(), None, 0).await["session"]
        .as_str()
        .unwrap()
        .to_owned();
    for (i, task) in [watched, other].into_iter().enumerate() {
        send(
            &mut socket,
            json!({"type": "DEADMAN", "request": format!("arm-{i}"), "task": task.to_string(), "seconds": 15}),
        )
        .await;
        assert_eq!(recv(&mut socket).await["type"], "ACCEPTED");
    }
    socket.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    // takt was serving all along (a fresh beat), and the window has been gone a minute.
    facade::session::deadman::sweep(&ctx, 100).await.unwrap();
    sqlx::query(
        "UPDATE facade_callersession SET last_seen = now() - interval '60 seconds' WHERE id = $1",
    )
    .bind(&session)
    .execute(&ctx.db)
    .await
    .unwrap();
    // Only `watched` is due: `other` was disarmed meanwhile.
    sqlx::query(
        "UPDATE facade_task SET deadman_seconds = NULL, deadman_session_id = NULL WHERE id = $1",
    )
    .bind(other)
    .execute(&ctx.db)
    .await
    .unwrap();
    facade::session::deadman::sweep(&ctx, 100).await.unwrap();
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM facade_taskevent WHERE task_id = $1 ORDER BY id")
            .bind(watched)
            .fetch_all(&ctx.db)
            .await
            .unwrap();
    assert_eq!(kinds, vec!["CANCELLING", "LOG"]);
    let disarmed: Option<i32> =
        sqlx::query_scalar("SELECT deadman_seconds FROM facade_task WHERE id = $1")
            .bind(watched)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(disarmed, None);
    let untouched: i64 =
        sqlx::query_scalar("SELECT count(*) FROM facade_taskevent WHERE task_id = $1")
            .bind(other)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(untouched, 0);

    // Armed again, the window gone a minute, but takt was down for those minutes: nothing fires.
    let rearmed = task(&ctx, agent, action, Some(caller)).await;
    sqlx::query(
        "UPDATE facade_task SET deadman_seconds = 15, deadman_session_id = $2 WHERE id = $1",
    )
    .bind(rearmed)
    .bind(&session)
    .execute(&ctx.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE facade_callersession SET last_seen = now() - interval '60 seconds' WHERE id = $1",
    )
    .bind(&session)
    .execute(&ctx.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE facade_sweepbeat SET at = now() - interval '10 minutes' WHERE name = 'reaper'",
    )
    .execute(&ctx.db)
    .await
    .unwrap();
    assert_eq!(facade::session::deadman::sweep(&ctx, 100).await.unwrap(), 0);
}

#[tokio::test]
async fn a_window_back_after_its_grace_keeps_its_dead_man_runs() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let caller = caller_of(&ctx, &tokens, "caller").await;
    let task = task(&ctx, agent, action, Some(caller)).await;

    let mut socket = connect(&url).await;
    let old = hello(&mut socket, &tokens.caller(), None, 0).await["session"]
        .as_str()
        .unwrap()
        .to_owned();
    send(
        &mut socket,
        json!({"type": "DEADMAN", "request": "arm", "task": task.to_string(), "seconds": 300}),
    )
    .await;
    assert_eq!(recv(&mut socket).await["type"], "ACCEPTED");
    socket.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Its grace ran out: the record is gone.
    facade::session::registry::forget(&ctx, &old).await;

    let mut socket = connect(&url).await;
    let welcome = hello(&mut socket, &tokens.caller(), Some(&old), 0).await;
    assert_eq!(welcome["resumed"], false);
    let new = welcome["session"].as_str().unwrap();
    assert_ne!(new, old);
    let holder: Option<String> =
        sqlx::query_scalar("SELECT deadman_session_id FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(holder.as_deref(), Some(new));
}

#[test]
fn every_frame_in_the_wire_examples_reads_and_writes_back() {
    let examples: Value =
        serde_json::from_str(include_str!("fixtures/session_wire_examples.json")).unwrap();
    for frame in examples["client"].as_array().unwrap() {
        let parsed: Result<facade::session::frames::ClientFrame, _> =
            serde_json::from_value(frame.clone());
        assert!(parsed.is_ok(), "{frame}: {:?}", parsed.err());
    }
    for frame in examples["server"].as_array().unwrap() {
        let parsed: facade::session::frames::ServerFrame =
            serde_json::from_value(frame.clone()).unwrap_or_else(|e| panic!("{frame}: {e}"));
        assert_eq!(&serde_json::to_value(&parsed).unwrap(), frame);
    }
}

/// The first frame a fresh WATCH of `topic` gets.
async fn first_frame(socket: &mut Socket, topic: &str) -> Value {
    send(socket, json!({"type": "WATCH", "topic": topic})).await;
    let frame = recv(socket).await;
    assert_eq!(frame["type"], "RESYNC", "{topic}: {frame}");
    assert_eq!(frame["topic"], topic);
    frame
}

#[tokio::test]
async fn every_list_topic_starts_with_its_rows_and_follows() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let caller = caller_of(&ctx, &tokens, "caller").await;
    let root = task(&ctx, agent, action, Some(caller)).await;
    let child = task(&ctx, agent, action, Some(caller)).await;
    sqlx::query("UPDATE facade_task SET parent_id = $2, root_id = $2 WHERE id = $1")
        .bind(child)
        .bind(root)
        .execute(&ctx.db)
        .await
        .unwrap();

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.caller(), None, 0).await;

    let mine = first_frame(&mut socket, "tasks:mine").await;
    let ids: Vec<&str> = mine["snapshot"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&root.to_string().as_str()), "{ids:?}");
    assert!(
        !ids.contains(&child.to_string().as_str()),
        "a child is no root: {ids:?}"
    );

    let org = first_frame(&mut socket, "tasks:org").await;
    assert!(org["snapshot"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"].as_str() == Some(root.to_string().as_str())));
    let children = first_frame(&mut socket, &format!("children:{root}")).await;
    assert_eq!(children["snapshot"]["rows"][0]["id"], child.to_string());
    let agent_tasks = first_frame(&mut socket, &format!("agent:{agent}/tasks")).await;
    assert_eq!(agent_tasks["snapshot"]["rows"].as_array().unwrap().len(), 2);
    let agents = first_frame(&mut socket, "agents:org").await;
    assert_eq!(agents["snapshot"]["rows"][0]["id"], agent.to_string());

    // A report on the root reaches my tasks (and the org's), as the feeds carry it.
    report(
        &ctx,
        agent,
        json!({"type": "STARTED", "task": root.to_string()}),
    )
    .await;
    // The agent's tasks hear of it too: the task changed (its latest kind).
    let mut by_topic = std::collections::HashMap::new();
    while by_topic.len() < 3 {
        let frame = recv(&mut socket).await;
        assert_eq!(frame["type"], "DATA", "{frame}");
        let topic = frame["topic"].as_str().unwrap_or_default();
        if topic.starts_with("tasks:") && frame["item"]["event"].is_null() {
            continue; // the check's
        }
        by_topic.insert(
            frame["topic"].as_str().unwrap().to_owned(),
            frame["item"].clone(),
        );
    }
    assert_eq!(by_topic["tasks:mine"]["event"]["kind"], "STARTED");
    assert_eq!(by_topic["tasks:org"]["event"]["kind"], "STARTED");
    assert_eq!(
        by_topic[&format!("agent:{agent}/tasks")]["update"]["id"],
        root.to_string()
    );
}

#[tokio::test]
async fn a_state_starts_with_its_checkpoint_and_patches_and_follows() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, _) = agent(&ctx, &tokens).await;
    sqlx::query(
        "WITH d AS (
            INSERT INTO facade_statedefinition (name, hash, ports, description, organization_id)
            SELECT 'plate', $2, '[]', 'A state definition', organization_id FROM facade_agent WHERE id = $1 RETURNING id)
         INSERT INTO facade_state (interface, created_at, updated_at, agent_id, definition_id)
         SELECT 'plate', now(), now(), $1, d.id FROM d",
    )
    .bind(agent)
    .bind(uuid::Uuid::new_v4().to_string())
    .execute(&ctx.db)
    .await
    .unwrap();
    let patch = |rev: u64, value: &str| {
        json!({"type": "STATE_PATCH", "session_id": "s1", "global_rev": rev, "state_name": "plate",
               "ts": 1.0, "op": "replace", "path": "/barcode", "value": value, "old_value": null})
    };
    report(
        &ctx,
        agent,
        json!({"type": "SESSION_INIT", "session_id": "s1", "states": {"plate": {"barcode": "A0"}}}),
    )
    .await;
    report(&ctx, agent, patch(1, "A1")).await;
    report(&ctx, agent, patch(2, "A2")).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    let one = first_frame(&mut socket, &format!("state:{agent}/plate")).await;
    let plate = &one["snapshot"]["states"]["plate"]["value"];
    assert_eq!(plate["base"], json!({"barcode": "A0"}));
    assert_eq!(plate["patches"].as_array().unwrap().len(), 2);
    assert_eq!(one["snapshot"]["global_rev"], 2);
    let all = first_frame(&mut socket, &format!("states:{agent}")).await;
    assert_eq!(all["snapshot"]["global_rev"], 2);

    report(&ctx, agent, patch(3, "A3")).await;
    let mut topics = std::collections::HashSet::new();
    for _ in 0..2 {
        let frame = recv(&mut socket).await;
        assert_eq!(frame["type"], "DATA", "{frame}");
        assert_eq!(frame["item"]["global_rev"], 3);
        assert_eq!(frame["item"]["ops"][0]["value"], "A3");
        topics.insert(frame["topic"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        topics,
        [format!("state:{agent}/plate"), format!("states:{agent}")].into()
    );
}

#[tokio::test]
async fn the_catch_all_scope_and_admin_role_pass_as_in_graphql() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let admin = {
        let spec: StaticToken = serde_json::from_value(json!({
            "sub": format!("admin-{}", tokens.unique), "iss": "session-tests",
            "org": format!("o-{}", tokens.unique), "client_id": format!("c-admin-{}", tokens.unique),
            "client_app": format!("a-admin-{}", tokens.unique), "client_release": "1",
        }))
        .unwrap();
        let token = spec.to_token(chrono::Utc::now(), "raw");
        let identity = authentikate::expand::expand_token_context(&ctx.db, &token)
            .await
            .unwrap();
        let principal = CallerContext::load(
            &ctx.db,
            identity.user,
            identity.client,
            Some(identity.organization),
            vec![],
        )
        .await
        .unwrap();
        facade::backend::get_caller_for_context(&ctx.db, &principal)
            .await
            .unwrap()
    };
    let task = task(&ctx, agent, action, Some(admin)).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.admin(), None, 0).await;
    first_frame(&mut socket, &format!("task:{task}")).await;
    send(
        &mut socket,
        json!({"type": "DEADMAN", "request": "a1", "task": task.to_string(), "seconds": 60}),
    )
    .await;
    let answer = recv(&mut socket).await;
    assert_eq!(answer["type"], "ACCEPTED", "{answer}");
}

#[tokio::test]
async fn the_latest_run_of_an_action_starts_with_its_record_and_follows_the_next() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let implementation: i64 = sqlx::query_scalar(
        "INSERT INTO facade_implementation (interface, higher_order_config, created_at,
                                            updated_at, diagnostics, needs_token, provenance_audience,
                                            effects, execution, action_id, agent_id,
                                            dynamic_asks, dynamic_calls, dynamic_informs)
         VALUES ('echo', '{}', now(), now(), '[]', true, '[]', 'UNKNOWN', 'PLAIN',
                 $2, $1, true, true, true)
         RETURNING id",
    )
    .bind(agent)
    .bind(action)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    let first = task(&ctx, agent, action, None).await;
    sqlx::query("UPDATE facade_task SET implementation_id = $2 WHERE id = $1")
        .bind(first)
        .bind(implementation)
        .execute(&ctx.db)
        .await
        .unwrap();
    report(
        &ctx,
        agent,
        json!({"type": "PROGRESS", "task": first.to_string(), "progress": 10}),
    )
    .await;
    report(
        &ctx,
        agent,
        json!({"type": "PROGRESS", "task": first.to_string(), "progress": 50}),
    )
    .await;
    report(
        &ctx,
        agent,
        json!({"type": "YIELD", "task": first.to_string(), "returns": {"n": 1}}),
    )
    .await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    let snapshot = first_frame(&mut socket, &format!("latest:{agent}/echo")).await;
    assert_eq!(
        snapshot["snapshot"]["implementation"],
        implementation.to_string()
    );
    assert_eq!(snapshot["snapshot"]["latest"]["id"], first.to_string());
    let kinds: Vec<(&str, Option<i64>)> = snapshot["snapshot"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["kind"].as_str().unwrap(), e["progress"].as_i64()))
        .collect();
    // The newest of each kind its record is made of, oldest first.
    assert_eq!(kinds, vec![("PROGRESS", Some(50)), ("YIELD", None)]);

    // An action of no implementation: a snapshot that says so.
    let none = first_frame(&mut socket, &format!("latest:{agent}/nope")).await;
    assert_eq!(none["snapshot"]["implementation"], Value::Null);

    // The next run's events reach the topic.
    report(
        &ctx,
        agent,
        json!({"type": "COMPLETED", "task": first.to_string()}),
    )
    .await;
    let frame = recv(&mut socket).await;
    assert_eq!(frame["type"], "DATA", "{frame}");
    assert_eq!(frame["topic"], format!("latest:{agent}/echo"));
}

#[tokio::test]
async fn a_request_sent_again_while_it_runs_is_done_once() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let caller = caller_of(&ctx, &tokens, "caller").await;
    let task = task(&ctx, agent, action, Some(caller)).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.caller(), None, 0).await;
    // The same cancel twice, back to back: done again, the second would be refused
    // ("already cancelling"); claimed once, both get the first one's answer.
    let cancel = json!({"type": "CANCEL", "request": "c1", "task": task.to_string()});
    send(&mut socket, cancel.clone()).await;
    send(&mut socket, cancel).await;
    let first = recv(&mut socket).await;
    let second = recv(&mut socket).await;
    assert_eq!(first["type"], "ACCEPTED", "{first}");
    assert_eq!(second["type"], "ACCEPTED", "{second}");
    let cancellings: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM facade_taskevent WHERE task_id = $1 AND kind = 'CANCELLING'",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(cancellings, 1);
}

#[tokio::test]
async fn a_window_whose_timers_sleep_stays_connected_by_answering_pings() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    // No PING of its own for longer than the idle timeout (2 s here): only the socket's
    // automatic answers to the server's pings.
    let mut pings = 0;
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < until {
        match tokio::time::timeout(Duration::from_millis(500), socket.next()).await {
            Ok(Some(Ok(Message::Ping(_)))) => pings += 1,
            Ok(Some(Ok(Message::Close(frame)))) => panic!("closed: {frame:?}"),
            Ok(None) | Ok(Some(Err(_))) => panic!("the socket ended"),
            _ => {}
        }
    }
    assert!(pings >= 2, "{pings} pings");
}

#[tokio::test]
async fn a_window_back_on_a_new_socket_takes_its_session_over_from_the_old_one() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;

    let mut old = connect(&url).await;
    let session = hello(&mut old, &tokens.reader(), None, 0).await["session"]
        .as_str()
        .unwrap()
        .to_owned();
    // The old socket is still open as far as takt knows (its window lost it unnoticed).
    let mut new = connect(&url).await;
    let welcome = hello(&mut new, &tokens.reader(), Some(&session), 0).await;
    assert_eq!(welcome["resumed"], true, "{welcome}");
    assert_eq!(welcome["session"], session);

    // The old connection learns it at its next write, and ends.
    send(&mut old, json!({"type": "PING", "pos": 0})).await;
    let mut closed = None;
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < until && closed.is_none() {
        match tokio::time::timeout(Duration::from_millis(500), old.next()).await {
            Ok(Some(Ok(Message::Close(Some(frame))))) => closed = Some(u16::from(frame.code)),
            Ok(None) | Ok(Some(Err(_))) => break,
            _ => {}
        }
    }
    assert_eq!(closed, Some(4409));
    // The new one goes on.
    send(&mut new, json!({"type": "WATCH", "topic": "tasks:mine"})).await;
    assert_eq!(recv(&mut new).await["type"], "RESYNC");
}

/// An agent of the tests' organization with a state `plate` and a state session `s1` at rev 1.
async fn agent_with_state(ctx: &Context, tokens: &Tokens) -> (i64, i64, i64) {
    let (agent, _) = agent(ctx, tokens).await;
    let state: i64 = sqlx::query_scalar(
        "WITH d AS (
            INSERT INTO facade_statedefinition (name, hash, ports, description, organization_id)
            SELECT 'plate', $2, '[]', 'A state definition', organization_id FROM facade_agent WHERE id = $1 RETURNING id)
         INSERT INTO facade_state (interface, created_at, updated_at, agent_id, definition_id)
         SELECT 'plate', now(), now(), $1, d.id FROM d RETURNING id",
    )
    .bind(agent)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    report(
        ctx,
        agent,
        json!({"type": "SESSION_INIT", "session_id": "s1", "states": {"plate": {"barcode": "A0"}}}),
    )
    .await;
    report(ctx, agent, state_patch(1, "A1")).await;
    let session: i64 = sqlx::query_scalar("SELECT id FROM facade_session WHERE agent_id = $1")
        .bind(agent)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    (agent, state, session)
}

fn state_patch(rev: u64, value: &str) -> Value {
    json!({"type": "STATE_PATCH", "session_id": "s1", "global_rev": rev, "state_name": "plate",
           "ts": 1.0, "op": "replace", "path": "/barcode", "value": value, "old_value": null})
}

#[tokio::test]
async fn a_lost_state_patch_is_read_back_before_the_next() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, state, session) = agent_with_state(&ctx, &tokens).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    let snapshot = first_frame(&mut socket, &format!("states:{agent}")).await;
    assert_eq!(snapshot["snapshot"]["global_rev"], 1);

    // Revision 2 recorded, its broadcast lost; revision 3 arrives.
    sqlx::query(
        "INSERT INTO facade_patch (interface, timestamp, global_rev, agent_id, session_id, state_id, ops, qualifiers)
         VALUES ('plate', now(), 2, $1, $2, $3, '[{\"op\": \"replace\", \"path\": \"/barcode\", \"value\": \"A2\"}]', '[]')",
    )
    .bind(agent)
    .bind(session)
    .bind(state)
    .execute(&ctx.db)
    .await
    .unwrap();
    report(&ctx, agent, state_patch(3, "A3")).await;

    let two = recv(&mut socket).await;
    let three = recv(&mut socket).await;
    assert_eq!(
        (
            two["item"]["global_rev"].as_i64(),
            three["item"]["global_rev"].as_i64()
        ),
        (Some(2), Some(3))
    );
}

#[tokio::test]
async fn a_state_patch_after_a_newer_one_resends_the_state_whole() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, state, session) = agent_with_state(&ctx, &tokens).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    first_frame(&mut socket, &format!("state:{agent}/plate")).await;
    report(&ctx, agent, state_patch(3, "A3")).await;
    assert_eq!(recv(&mut socket).await["item"]["global_rev"], 3);

    // Revision 2 broadcast only now: after 3.
    let late = json!({"create": 0, "state": state, "agent": agent, "interface": "plate",
                      "ops": [{"op": "replace", "path": "/barcode", "value": "A2"}], "global_rev": 2,
                      "session": session, "timestamp": null, "task": null, "lifecycle": null, "qualifiers": []});
    kante::channel::broadcast(
        &ctx.channel_layer,
        facade::channels::PATCH,
        &late,
        &[format!("patches_state_{state}")],
    )
    .await
    .unwrap();
    let resync = recv(&mut socket).await;
    assert_eq!(
        (resync["type"].as_str(), resync["reason"].as_str()),
        (Some("RESYNC"), Some("out_of_order")),
        "{resync}"
    );
}

/// A state's revisions skip the other states', so a lost patch shows only in the check.
#[tokio::test]
async fn a_lost_state_patch_before_a_newer_one_resends_the_state_whole() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, state, session) = agent_with_state(&ctx, &tokens).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.reader(), None, 0).await;
    first_frame(&mut socket, &format!("state:{agent}/plate")).await;
    // Revision 2 recorded, its broadcast lost; revision 3 arrives.
    sqlx::query(
        "INSERT INTO facade_patch (interface, timestamp, global_rev, agent_id, session_id, state_id, ops, qualifiers)
         VALUES ('plate', now(), 2, $1, $2, $3, '[{\"op\": \"replace\", \"path\": \"/barcode\", \"value\": \"A2\"}]', '[]')",
    )
    .bind(agent)
    .bind(session)
    .bind(state)
    .execute(&ctx.db)
    .await
    .unwrap();
    report(&ctx, agent, state_patch(3, "A3")).await;
    // Whole again, unless a check came between the two and sent 2 in its place.
    let mut frame = recv(&mut socket).await;
    if frame["item"]["global_rev"] == 3 {
        frame = recv(&mut socket).await;
    }
    assert!(
        frame["reason"] == "out_of_order" || frame["item"]["global_rev"] == 2,
        "{frame}"
    );
}

#[tokio::test]
async fn a_list_row_whose_change_was_lost_is_sent_by_the_check() {
    let tokens = Tokens::new();
    let Some(ctx) = context(&tokens).await else {
        return;
    };
    let url = serve(&ctx).await;
    let (agent, action) = agent(&ctx, &tokens).await;
    let caller = caller_of(&ctx, &tokens, "caller").await;
    let task = task(&ctx, agent, action, Some(caller)).await;

    let mut socket = connect(&url).await;
    hello(&mut socket, &tokens.caller(), None, 0).await;
    first_frame(&mut socket, "tasks:mine").await;
    // Ended, and nothing said so.
    sqlx::query(
        "UPDATE facade_task SET is_done = true, finished_at = now(), updated_at = now(),
                revision = revision + 1 WHERE id = $1",
    )
    .bind(task)
    .execute(&ctx.db)
    .await
    .unwrap();
    let found = recv(&mut socket).await;
    assert_eq!(found["item"]["update"]["id"], task.to_string(), "{found}");
    assert_eq!(found["item"]["update"]["is_done"], true);
}
