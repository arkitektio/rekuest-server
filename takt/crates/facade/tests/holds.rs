//! Held work against a database the Python server migrated: a child an agent asks for under an
//! ASK run waits for a person, a decision releases or denies it, AUTO runs straight through,
//! and a task's own hold gets its answer back. Needs `TAKT_TEST_DATABASE_URL` and
//! `TAKT_TEST_REDIS_URL` (`eval "$(scripts/test-db.sh)"`).

use std::sync::Arc;

use authentikate::base_models::StaticToken;
use chrono::{DateTime, Utc};
use facade::backend::{self, AssignInput, AssignOrigin, BackendError, Control};
use facade::caller_context::CallerContext;
use facade::consumers::agent_protocol::child_mirrors;
use facade::consumers::connections::Connections;
use facade::halfway::Outcome;
use facade::holds;
use facade::message_router::route;
use facade::messages::{AgentFrame, ToAgent};
use facade::provenance::keys::InstanceKey;
use facade::settings::Settings;
use facade::Context;
use serde_json::{json, Value};

/// The conformance stack's instance key.
const PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
    MC4CAQAwBQYDK2VwBCIEILK+rl9gVEjfKGiye+mLLjfEUGIdoP0WPC8lMZS3NYK2\n\
    -----END PRIVATE KEY-----\n";

async fn context() -> Option<Context> {
    let db_url = std::env::var("TAKT_TEST_DATABASE_URL").ok()?;
    let redis_url = std::env::var("TAKT_TEST_REDIS_URL").ok()?;
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(20)
        .connect(&db_url)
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
        settings: Arc::new(Settings {
            instance_key: Some(Arc::new(InstanceKey::from_pem(PEM).unwrap())),
            ..Settings::default()
        }),
        verifier: Arc::new(authentikate::Verifier::new(auth)),
        connections: Connections::default(),
        channel_layer,
    })
}

/// One person in one organization: the apps they run (agents) and the clients they decide from
/// share their user, each with a client of its own.
struct Person {
    sub: String,
    org: String,
}

impl Person {
    fn new() -> Self {
        let unique = uuid::Uuid::new_v4().simple().to_string();
        Self {
            sub: format!("s-{unique}"),
            org: format!("o-{unique}"),
        }
    }

    /// Someone else in the same organization.
    fn colleague(&self) -> Self {
        Self {
            sub: format!("s-{}", uuid::Uuid::new_v4().simple()),
            org: self.org.clone(),
        }
    }

    async fn identity(&self, ctx: &Context) -> authentikate::expand::ExpandedTokenContext {
        let client = uuid::Uuid::new_v4().simple().to_string();
        let spec: StaticToken = serde_json::from_value(json!({
            "sub": self.sub, "iss": "hold-tests", "org": self.org,
            "client_id": format!("c-{client}"), "client_app": format!("a-{client}"), "client_release": "1",
        }))
        .unwrap();
        authentikate::expand::expand_token_context(&ctx.db, &spec.to_token(Utc::now(), "raw"))
            .await
            .unwrap()
    }

    /// A live agent of an app of theirs.
    async fn agent(&self, ctx: &Context) -> i64 {
        let identity = self.identity(ctx).await;
        let agent = facade::registration::ensure_agent(
            &ctx.db,
            identity.client,
            identity.user,
            identity.organization,
        )
        .await
        .unwrap();
        // A test agent is granted everything: the run-time gates are tested on their own.
        sqlx::query("UPDATE facade_agent SET connected = true, last_seen = now(), granted_scopes = '[\"rekuest_all\"]' WHERE id = $1")
            .bind(agent)
            .execute(&ctx.db)
            .await
            .unwrap();
        agent
    }

    /// Them in a UI: their user, a client that is no agent's.
    async fn at_a_desk(&self, ctx: &Context) -> CallerContext {
        let identity = self.identity(ctx).await;
        CallerContext::load(
            &ctx.db,
            identity.user,
            identity.client,
            Some(identity.organization),
            vec![],
        )
        .await
        .unwrap()
    }
}

/// An action of `agent` with one `INT` port `x`, and its implementation: `(action, implementation)`.
async fn action(ctx: &Context, agent: i64) -> (i64, i64) {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let ports =
        json!([{"key": "x", "kind": "INT", "nullable": false, "effects": [], "validators": []}]);
    let action: i64 = sqlx::query_scalar(
        "INSERT INTO facade_action (defined_at, key, version, pure, idempotent, stateful,
                                    kind, name, description, scope, hash, args, returns,
                                    arg_count, return_count, app_id, organization_id)
         SELECT now(), 'echo', '1', false, false, false, 'FUNCTION', 'Echo', '', 'GLOBAL', $2,
                $3, '[]', 1, 0, a.app_id, a.organization_id FROM facade_agent a WHERE a.id = $1
         RETURNING id",
    )
    .bind(agent)
    .bind(format!("hash-{unique}"))
    .bind(&ports)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    let implementation: i64 = sqlx::query_scalar(
        "INSERT INTO facade_implementation (interface, higher_order_config, created_at,
                                            updated_at, diagnostics, needs_token, provenance_audience,
                                            effects, execution, action_id, agent_id,
                                            dynamic_asks, dynamic_calls, dynamic_informs)
         SELECT 'echo', '{}', now(), now(), '[]', true, '[\"mikro\"]', 'UNKNOWN', 'PLAIN',
                $2, a.id, true, true, true FROM facade_agent a WHERE a.id = $1
         RETURNING id",
    )
    .bind(agent)
    .bind(action)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    (action, implementation)
}

fn frame(value: Value) -> AgentFrame {
    let mut value = value;
    value
        .as_object_mut()
        .unwrap()
        .entry("id")
        .or_insert_with(|| json!(uuid::Uuid::new_v4().to_string()));
    serde_json::from_value(value).unwrap()
}

/// The frames queued for an agent, oldest first.
async fn queued(ctx: &Context, agent: i64) -> Vec<Value> {
    let frames = facade::consumers::agent_queue::waiting(ctx, agent)
        .await
        .unwrap();
    frames
        .iter()
        .map(|f| serde_json::from_str(f).unwrap())
        .collect()
}

/// The frames queued for an agent, taken as a connected agent takes them: the next call sees
/// only what came since.
async fn taken(ctx: &Context, agent: i64) -> Vec<Value> {
    let frames = queued(ctx, agent).await;
    sqlx::query("DELETE FROM facade_command WHERE agent_id = $1")
        .bind(agent)
        .execute(&ctx.db)
        .await
        .unwrap();
    let key = facade::consumers::agent_queue::priority_key(&ctx.settings, agent);
    let _: () = redis::AsyncCommands::del(&mut ctx.redis.clone(), key)
        .await
        .unwrap();
    frames
}

fn echo(implementation: i64, x: i64) -> AssignInput {
    AssignInput {
        implementation: Some(implementation.to_string()),
        args: json!({"x": x}).as_object().unwrap().clone(),
        ..AssignInput::default()
    }
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    latest_event_kind: String,
    is_done: bool,
    dispatched_at: Option<DateTime<Utc>>,
    dispatch_attempts: i16,
    policy: String,
}

async fn row(ctx: &Context, task: i64) -> Row {
    sqlx::query_as(
        "SELECT latest_event_kind, is_done, dispatched_at, dispatch_attempts, policy
           FROM facade_task WHERE id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap()
}

async fn events(ctx: &Context, task: i64) -> Vec<(String, Option<String>, Option<Value>)> {
    sqlx::query_as(
        "SELECT kind, message, value FROM facade_taskevent WHERE task_id = $1 ORDER BY id",
    )
    .bind(task)
    .fetch_all(&ctx.db)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(kind, message, value): (String, Option<String>, Option<sqlx::types::Json<Value>>)| {
            (kind, message, value.map(|v| v.0))
        },
    )
    .collect()
}

fn kinds(events: &[(String, Option<String>, Option<Value>)]) -> Vec<&str> {
    events.iter().map(|(kind, ..)| kind.as_str()).collect()
}

/// A root the person starts on `implementation` from their desk, with `policy`.
async fn root(ctx: &Context, desk: &CallerContext, implementation: i64, policy: &str) -> i64 {
    backend::assign_with_status(
        ctx,
        desk,
        &AssignInput {
            policy: Some(policy.into()),
            ..echo(implementation, 1)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task
}

/// The child `agent` asks for under `parent`, over its socket, with a prompt.
async fn ask(ctx: &Context, agent: i64, parent: i64, implementation: i64) -> i64 {
    let reply = route(
        ctx,
        agent,
        &frame(json!({
            "type": "ASSIGN_REQUEST", "parent": parent.to_string(),
            "implementation": implementation.to_string(), "args": {"x": 2},
            "prompt": {"title": "Delegate the echo", "description": "It echoes better than I do."},
        })),
        None,
    )
    .await
    .unwrap();
    let Some(ToAgent::AssignResponse {
        task: Some(task),
        created: true,
        ..
    }) = reply
    else {
        panic!("{reply:?}")
    };
    task.parse().unwrap()
}

#[tokio::test]
async fn an_asked_child_waits_until_its_person_approves_it() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;

    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;

    let held = row(&ctx, child).await;
    assert_eq!(
        (
            held.latest_event_kind.as_str(),
            held.dispatched_at,
            held.dispatch_attempts,
            held.policy.as_str()
        ),
        ("HELD", None, 0, "ASK")
    );
    assert!(queued(&ctx, runner).await.is_empty(), "nothing is sent");
    let child_events = events(&ctx, child).await;
    assert_eq!(kinds(&child_events), ["HELD"]);
    let (_, message, value) = &child_events[0];
    assert_eq!(message.as_deref(), Some("Delegate the echo"));
    let value = value.as_ref().unwrap();
    assert_eq!(value["kind"], "assign");
    assert_eq!(
        value["prompt"]["description"],
        "It echoes better than I do."
    );
    assert_eq!(value["action"]["name"], "Echo");
    assert_eq!(value["agent"]["id"], runner.to_string());
    assert_eq!(value["args"], json!({"x": 2}));
    assert_eq!(value["caller_task"], parent.to_string());
    let parent_events = events(&ctx, parent).await;
    assert_eq!(
        kinds(&parent_events),
        ["HELD"],
        "the parent's run is told it waits"
    );
    assert_eq!(
        parent_events[0].2.as_ref().unwrap()["held"],
        child.to_string()
    );
    assert_eq!(
        row(&ctx, parent).await.latest_event_kind,
        "QUEUED",
        "the parent itself runs on"
    );

    // Its caller is told the child is held, with the prompt; the parent's HELD is not mirrored.
    let mirrors = child_mirrors(&ctx, &child.to_string()).await.unwrap();
    assert!(
        matches!(&mirrors[..], [ToAgent::HeldEvent { prompt: Some(prompt), .. }] if prompt.title == "Delegate the echo"),
        "{mirrors:?}"
    );
    assert!(child_mirrors(&ctx, &parent.to_string())
        .await
        .unwrap()
        .is_empty());

    // A held child is decided, not resumed or paused.
    for control in [Control::Resume { step: false }, Control::Pause] {
        assert!(matches!(
            backend::request_control(&ctx, &child.to_string(), control, None).await,
            Err(BackendError::Refused(_))
        ));
    }
    // The agent that asked cannot approve it, and neither can another user.
    let from_the_asker = CallerContext::from_agent(&ctx.db, asker, vec![])
        .await
        .unwrap();
    assert!(matches!(
        holds::decide(&ctx, &from_the_asker, &child.to_string(), true, None, None).await,
        Err(BackendError::Forbidden(_))
    ));
    let colleague = person.colleague().at_a_desk(&ctx).await;
    assert!(matches!(
        holds::decide(&ctx, &colleague, &child.to_string(), true, None, None).await,
        Err(BackendError::Forbidden(_))
    ));

    holds::decide(
        &ctx,
        &desk,
        &child.to_string(),
        true,
        Some("go ahead".into()),
        None,
    )
    .await
    .unwrap();
    let approved = row(&ctx, child).await;
    assert_eq!(
        (
            approved.latest_event_kind.as_str(),
            approved.dispatch_attempts
        ),
        ("QUEUED", 1)
    );
    assert!(approved.dispatched_at.is_some());
    let sent = queued(&ctx, runner).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (&sent[0]["type"], &sent[0]["task"], &sent[0]["message"]),
        (
            &json!("ASSIGN"),
            &json!(child.to_string()),
            &json!("go ahead")
        )
    );
    let child_events = events(&ctx, child).await;
    assert_eq!(kinds(&child_events), ["HELD", "DECIDED", "QUEUED"]);
    let decided = child_events[1].2.as_ref().unwrap();
    assert_eq!(
        (&decided["approved"], &decided["answer"], &decided["auto"]),
        (&json!(true), &json!("go ahead"), &json!(false))
    );
    assert_eq!(decided["user"], person.sub);
    assert_eq!(kinds(&events(&ctx, parent).await), ["HELD", "DECIDED"]);

    assert!(matches!(
        holds::decide(&ctx, &desk, &child.to_string(), true, None, None).await,
        Err(BackendError::Refused(_))
    ));
}

#[tokio::test]
async fn a_denied_child_never_runs_and_its_caller_is_told() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;
    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;

    holds::decide(
        &ctx,
        &desk,
        &child.to_string(),
        false,
        Some("not now".into()),
        None,
    )
    .await
    .unwrap();
    let denied = row(&ctx, child).await;
    assert_eq!(
        (denied.latest_event_kind.as_str(), denied.is_done),
        ("DENIED", true)
    );
    assert!(queued(&ctx, runner).await.is_empty());
    assert_eq!(
        kinds(&events(&ctx, child).await),
        ["HELD", "DECIDED", "DENIED"]
    );
    let mirrors = child_mirrors(&ctx, &child.to_string()).await.unwrap();
    assert!(
        matches!(mirrors.last(), Some(ToAgent::DeniedEvent { answer: Some(answer), .. }) if answer == "not now"),
        "{mirrors:?}"
    );
}

#[tokio::test]
async fn a_held_child_cancelled_before_anyone_decided_is_settled() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;
    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;

    backend::request_control(&ctx, &child.to_string(), Control::Cancel, None)
        .await
        .unwrap();
    let cancelled = row(&ctx, child).await;
    assert_eq!(
        (cancelled.latest_event_kind.as_str(), cancelled.is_done),
        ("CANCELLED", true)
    );
    assert!(queued(&ctx, runner).await.is_empty(), "nothing is sent");
}

#[tokio::test]
async fn an_auto_run_hands_every_child_on_and_a_child_cannot_change_that() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;

    let parent = root(&ctx, &desk, workflow, "AUTO").await;
    let child = ask(&ctx, asker, parent, echoing).await;
    let running = row(&ctx, child).await;
    assert_eq!(
        (running.latest_event_kind.as_str(), running.policy.as_str()),
        ("QUEUED", "AUTO")
    );
    assert_eq!(queued(&ctx, runner).await.len(), 1);
    // ... and so are its children's children.
    let grandchild = ask(&ctx, runner, child, workflow).await;
    assert_eq!(row(&ctx, grandchild).await.latest_event_kind, "QUEUED");

    // Under ASK, a child that names AUTO is still held: the parent's policy is the child's.
    let asking = root(&ctx, &desk, workflow, "ASK").await;
    let insisting = backend::assign_with_status(
        &ctx,
        &CallerContext::from_agent(&ctx.db, asker, vec![])
            .await
            .unwrap(),
        &AssignInput {
            parent: Some(asking.to_string()),
            policy: Some("AUTO".into()),
            ..echo(echoing, 3)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    let insisting = row(&ctx, insisting.task).await;
    assert_eq!(
        (
            insisting.latest_event_kind.as_str(),
            insisting.policy.as_str()
        ),
        ("HELD", "ASK")
    );

    assert!(matches!(
        backend::assign_with_status(
            &ctx,
            &desk,
            &AssignInput {
                policy: Some("SOMETIMES".into()),
                ..echo(workflow, 1)
            },
            AssignOrigin::default()
        )
        .await,
        Err(BackendError::Refused(_))
    ));
    // A root that says nothing asks.
    let unsaid =
        backend::assign_with_status(&ctx, &desk, &echo(workflow, 1), AssignOrigin::default())
            .await
            .unwrap();
    assert_eq!(row(&ctx, unsaid.task).await.policy, "ASK");
}

#[tokio::test]
async fn a_task_that_holds_itself_gets_the_answer_back() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;
    let hold = |task: i64| {
        frame(json!({
            "type": "HELD", "task": task.to_string(), "message": "Overwrite the blok?",
            "prompt": {"title": "Overwrite the blok", "description": "It replaces what is there."},
        }))
    };
    let decides = |frames: Vec<Value>| -> Vec<Value> {
        // Without the id the transport stamps on every frame.
        frames
            .into_iter()
            .filter(|f| f["type"] == "DECIDE")
            .map(|mut f| {
                f.as_object_mut().unwrap().remove("id");
                f
            })
            .collect()
    };

    // Under ASK it waits for a person, and a denial does not end it.
    let asking = root(&ctx, &desk, workflow, "ASK").await;
    route(&ctx, holder, &hold(asking), None).await.unwrap();
    assert_eq!(row(&ctx, asking).await.latest_event_kind, "HELD");
    assert!(decides(queued(&ctx, holder).await).is_empty());
    let from_the_holder = CallerContext::from_agent(&ctx.db, holder, vec![])
        .await
        .unwrap();
    assert!(matches!(
        holds::decide(
            &ctx,
            &from_the_holder,
            &asking.to_string(),
            true,
            None,
            None
        )
        .await,
        Err(BackendError::Forbidden(_))
    ));
    holds::decide(
        &ctx,
        &desk,
        &asking.to_string(),
        false,
        Some("keep it".into()),
        None,
    )
    .await
    .unwrap();
    let after = row(&ctx, asking).await;
    assert_eq!(
        (after.latest_event_kind.as_str(), after.is_done),
        ("DECIDED", false)
    );
    assert_eq!(
        decides(queued(&ctx, holder).await),
        [
            json!({"type": "DECIDE", "task": asking.to_string(), "approved": false, "answer": "keep it", "auto": false})
        ]
    );
    let held = events(&ctx, asking).await;
    assert_eq!(kinds(&held), ["HELD", "DECIDED"]);
    assert_eq!(held[0].2.as_ref().unwrap()["kind"], "self");

    // Under AUTO the server approves it at once.
    let auto = root(&ctx, &desk, workflow, "AUTO").await;
    route(&ctx, holder, &hold(auto), None).await.unwrap();
    let auto_events = events(&ctx, auto).await;
    assert_eq!(kinds(&auto_events), ["HELD", "DECIDED"]);
    assert_eq!(auto_events[1].2.as_ref().unwrap()["auto"], true);
    assert!(decides(queued(&ctx, holder).await).contains(
        &json!({"type": "DECIDE", "task": auto.to_string(), "approved": true, "auto": true})
    ));
}

/// The mirrors that reach `agent`'s caller group within a few seconds of `act`.
async fn mirrored_to(
    ctx: &Context,
    agent: i64,
    act: impl std::future::Future<Output = ()>,
) -> Vec<ToAgent> {
    let caller = facade::persist::caller_ops::get_or_create_caller_id(&ctx.db, agent)
        .await
        .unwrap();
    let (channel, mut inbox) = ctx.channel_layer.subscribe("specific").await.unwrap();
    ctx.channel_layer
        .group_add(&format!("task_caller_{caller}"), &channel)
        .await
        .unwrap();
    act.await;
    let mut mirrors = vec![];
    while let Ok(Some(message)) =
        tokio::time::timeout(std::time::Duration::from_millis(1500), inbox.recv()).await
    {
        if let Some(mirror) = facade::caller_events::mirror_of_channel_message(&message) {
            mirrors.push(mirror);
        }
    }
    ctx.channel_layer.unsubscribe(&channel);
    mirrors
}

fn cancelled(mirrors: &[ToAgent], task: i64) -> bool {
    mirrors.iter().any(
        |mirror| matches!(mirror, ToAgent::CancelledEvent(event) if event.task == task.to_string()),
    )
}

#[tokio::test]
async fn cancelling_the_root_ends_its_held_child_at_once_and_tells_its_caller() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;
    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;

    // The root's cancel is a request its agent confirms later; the held child has no agent to
    // confirm anything, so it ends with the request.
    let mirrors = mirrored_to(&ctx, asker, async {
        backend::request_control(&ctx, &parent.to_string(), Control::Cancel, None)
            .await
            .unwrap();
    })
    .await;
    let ended = row(&ctx, child).await;
    assert_eq!(
        (ended.latest_event_kind.as_str(), ended.is_done),
        ("CANCELLED", true)
    );
    assert_eq!(
        row(&ctx, parent).await.latest_event_kind,
        "QUEUED",
        "the root waits for its agent"
    );
    assert!(queued(&ctx, runner).await.is_empty(), "nothing is sent");
    // Its caller still runs the task that asked: the end waits in that agent's own queue,
    // behind the root's cancel, and is not sent the best-effort way as well.
    let sent = queued(&ctx, asker).await;
    let kinds: Vec<&str> = sent.iter().filter_map(|f| f["type"].as_str()).collect();
    assert_eq!(
        kinds,
        ["ASSIGN", "HELD_EVENT", "CANCEL", "CANCELLED_EVENT"],
        "what its child goes through reaches it in order, with its own work"
    );
    assert_eq!(sent[3]["task"], child.to_string());
    assert!(!cancelled(&mirrors, child), "{mirrors:?}");
}

#[tokio::test]
async fn a_held_child_never_outlives_its_parent() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;
    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;

    // The parent ends on its own (here it fails) while the child still waits.
    let mirrors = mirrored_to(&ctx, asker, async {
        for report in [
            json!({"type": "STARTED", "task": parent.to_string()}),
            json!({"type": "FAILED", "task": parent.to_string(), "error": "gave up"}),
        ] {
            route(&ctx, asker, &frame(report), None).await.unwrap();
        }
    })
    .await;
    let ended = row(&ctx, child).await;
    assert_eq!(
        (ended.latest_event_kind.as_str(), ended.is_done),
        ("CANCELLED", true)
    );
    assert!(cancelled(&mirrors, child), "{mirrors:?}");
    assert!(matches!(
        holds::decide(&ctx, &desk, &child.to_string(), true, None, None).await,
        Err(BackendError::Refused(_))
    ));
}

/// The standard catalog of `agent`'s organization, drawing `Box`.
async fn standard_catalog(ctx: &Context, agent: i64) {
    sqlx::query(
        "INSERT INTO facade_module (name, components, operations, widget_defaults, organization_id)
         SELECT 'orkestrator', '[{\"name\": \"Box\"}]', '[]', '[]', organization_id FROM facade_agent WHERE id = $1
         ON CONFLICT (organization_id, name) DO UPDATE SET components = excluded.components",
    )
    .bind(agent)
    .execute(&ctx.db)
    .await
    .unwrap();
}

#[derive(Debug, sqlx::FromRow)]
struct Shown {
    scope: String,
    task_role: Option<String>,
    owner_task_id: Option<i64>,
    args: sqlx::types::Json<Value>,
    blok_owner: Option<i64>,
    returns: sqlx::types::Json<Value>,
}

async fn shown(ctx: &Context, materialized: i64) -> Option<Shown> {
    sqlx::query_as(
        "SELECT m.scope, m.task_role, m.owner_task_id, m.args, b.owner_task_id AS blok_owner, b.returns
           FROM facade_materializedblok m JOIN facade_blok b ON b.id = m.blok_id WHERE m.id = $1",
    )
    .bind(materialized)
    .fetch_optional(&ctx.db)
    .await
    .unwrap()
}

async fn bound(ctx: &Context, materialized: i64) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT key, agent_id FROM facade_blokagentmapping WHERE materialized_blok_id = $1 ORDER BY key",
    )
    .bind(materialized)
    .fetch_all(&ctx.db)
    .await
    .unwrap()
}

fn of_type(frames: Vec<Value>, kind: &str) -> Vec<Value> {
    frames
        .into_iter()
        .filter(|f| f["type"] == kind)
        .map(|mut f| {
            f.as_object_mut().unwrap().remove("id");
            f
        })
        .collect()
}

#[tokio::test]
async fn a_task_asks_through_a_blok_it_writes_and_gets_the_values_back() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;
    let images = json!([
        {"__identifier": "@mikro/image", "object": "7"},
        {"__identifier": "@mikro/image", "object": "8"},
    ]);
    let ask = |task: i64| {
        frame(json!({
            "type": "HELD", "task": task.to_string(), "message": "Which one?",
            "blok": {
                "source": "<Blok kind=\"task\" context=\"panel\"><Box/></Blok>", "name": "Pick an image", "args": {"images": images},
                "returns": [{"key": "image", "kind": "STRUCTURE", "identifier": "@mikro/image",
                             "nullable": false, "effects": []}],
            },
        }))
    };

    let asking = root(&ctx, &desk, workflow, "ASK").await;
    route(&ctx, holder, &ask(asking), None).await.unwrap();
    let refused = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
    assert!(refused.is_empty(), "{refused:?}");
    assert_eq!(row(&ctx, asking).await.latest_event_kind, "HELD");
    let held = events(&ctx, asking).await;
    let materialized: i64 = held[0].2.as_ref().unwrap()["blok"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let blok = shown(&ctx, materialized).await.unwrap();
    assert_eq!(
        (
            blok.scope.as_str(),
            blok.task_role.as_deref(),
            blok.owner_task_id,
            blok.blok_owner
        ),
        ("TASK", Some("ASK"), Some(asking), Some(asking))
    );
    assert_eq!(blok.args.0, json!({"images": images}));
    assert_eq!(blok.returns.0[0]["key"], "image");
    assert_eq!(
        bound(&ctx, materialized).await,
        [("self".to_string(), holder)]
    );

    // The answer is checked against the blok's returns: nothing answered misses the required image.
    assert!(matches!(
        holds::decide(&ctx, &desk, &asking.to_string(), true, None, None).await,
        Err(BackendError::Refused(_))
    ));
    // The answer is checked against the blok's returns.
    let not_an_image = json!({"image": 3}).as_object().unwrap().clone();
    assert!(matches!(
        holds::decide(
            &ctx,
            &desk,
            &asking.to_string(),
            true,
            None,
            Some(not_an_image)
        )
        .await,
        Err(BackendError::Refused(_))
    ));
    let picked = json!({"image": {"__identifier": "@mikro/image", "object": "8"}});
    holds::decide(
        &ctx,
        &desk,
        &asking.to_string(),
        true,
        None,
        Some(picked.as_object().unwrap().clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        of_type(queued(&ctx, holder).await, "DECIDE"),
        [
            json!({"type": "DECIDE", "task": asking.to_string(), "approved": true, "auto": false, "values": picked})
        ]
    );
    let decided = events(&ctx, asking).await;
    assert_eq!(kinds(&decided), ["HELD", "DECIDED"]);
    assert_eq!(decided[1].2.as_ref().unwrap()["values"], picked);

    // Auto-mode cannot answer for a person: an ask waits under AUTO too.
    let auto = root(&ctx, &desk, workflow, "AUTO").await;
    route(&ctx, holder, &ask(auto), None).await.unwrap();
    assert_eq!(kinds(&events(&ctx, auto).await), ["HELD"]);

    // A plain hold carries no values.
    let plain = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "HELD", "task": plain.to_string()})),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        holds::decide(
            &ctx,
            &desk,
            &plain.to_string(),
            true,
            None,
            Some(picked.as_object().unwrap().clone())
        )
        .await,
        Err(BackendError::Refused(_))
    ));
}

#[tokio::test]
async fn a_blok_that_cannot_be_made_refuses_the_hold_and_says_why() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;

    for (blok, why) in [
        (json!({"source": "<Box"}), "does not hold"),
        (json!({"key": "nothing"}), "declares no ask"),
        (
            json!({"source": "<Blok kind=\"task\" context=\"panel\"><Box/></Blok>", "agent_mappings": {"other": "1"}}),
            "no dependency",
        ),
    ] {
        let task = root(&ctx, &desk, workflow, "ASK").await;
        route(
            &ctx,
            holder,
            &frame(json!({"type": "HELD", "task": task.to_string(), "blok": blok})),
            None,
        )
        .await
        .unwrap();
        assert_ne!(row(&ctx, task).await.latest_event_kind, "HELD", "{blok}");
        let refusals = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
        let refusal = refusals
            .iter()
            .find(|f| f["task"].as_str() == Some(task.to_string().as_str()))
            .unwrap_or_else(|| panic!("no refusal for {blok}"));
        let reason = refusal["reason"].as_str().unwrap();
        assert!(reason.contains(why), "{blok}: {reason}");
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM facade_materializedblok WHERE owner_task_id = $1",
        )
        .bind(task)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
        assert_eq!(left, 0, "{blok}");
    }
}

/// What the UI catalog lacks is the UI's to draw (as an inline error) and to tell: the task
/// still holds, and the server, which reads no catalog, stores no finding for it.
#[tokio::test]
async fn a_blok_the_catalog_does_not_know_still_holds() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;

    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "HELD", "task": task.to_string(), "blok": {"source": "<Blok kind=\"task\" context=\"panel\"><Box><Knob/></Box></Blok>"}})),
        None,
    )
    .await
    .unwrap();
    assert_eq!(row(&ctx, task).await.latest_event_kind, "HELD");
    let findings: Value = sqlx::query_scalar(
        "SELECT b.diagnostics FROM facade_materializedblok m JOIN facade_blok b ON b.id = m.blok_id
          WHERE m.owner_task_id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(findings, json!([]), "{findings}");
}

/// A `source` blok sent with a task keeps what it says, as a declared blok does: its vocab,
/// catalogs, module and demo beside its tree, and its locals, queries and subscriptions in it
/// (its locals resolved beside, by node). Sent beside its tree, they are refused.
#[tokio::test]
async fn a_source_blok_keeps_what_it_declares() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;
    let source = concat!(
        r#"<Blok kind="task" context="panel">"#,
        r#"<local name="note" kind="STRING" default="" persist />"#,
        r#"<query name="positions" service="mikro" document="query Positions { positions { id } }" poll={5.0} more="positions" />"#,
        r#"<subscription name="live" service="mikro" document="subscription Live { live { id } }" keep={3} history="positions" />"#,
        r#"<Box><Input bind={note} /></Box></Blok>"#,
    );

    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({
            "type": "INFORM", "task": task.to_string(),
            "blok": {
                "source": source, "vocab": 2, "catalogs": ["ui@1"], "module": "orkestrator",
                "demo": {"args": {"done": 5}},
            },
        })),
        None,
    )
    .await
    .unwrap();
    let refused = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
    assert!(refused.is_empty(), "{refused:?}");
    assert_stored(&ctx, task).await;

    // As arkitekt-runtime dumps it: every unset field null.
    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({
            "type": "INFORM", "task": task.to_string(),
            "blok": {"key": null, "id": null, "source": source, "name": null, "args": null,
                     "returns": [{"key": "image", "label": null, "kind": "STRUCTURE", "description": null,
                                  "identifier": "@mikro/image", "nullable": false, "effects": null, "choices": null,
                                  "reference_unit": null, "proposed_units": null, "dimension": null,
                                  "children": null, "widget": null, "provides": null}],
                     "dependencies": null, "agent_mappings": null, "vocab": 2, "catalogs": ["ui@1"],
                     "locals": null,
                     "demo": {"deps": null, "args": {"done": 5}, "task": null, "queries": null, "subscriptions": null},
                     "queries": null, "subscriptions": null,
                     "module": "orkestrator"},
        })),
        None,
    )
    .await
    .unwrap();
    let refused = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
    assert!(refused.is_empty(), "{refused:?}");
    assert_stored(&ctx, task).await;

    // Locals beside the tree are no more.
    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({
            "type": "INFORM", "task": task.to_string(),
            "blok": {"source": source, "locals": [{"key": "other", "kind": "STRING"}]},
        })),
        None,
    )
    .await
    .unwrap();
    let refused = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
    assert_eq!(refused.len(), 1, "{refused:?}");
}

async fn assert_stored(ctx: &Context, task: i64) {
    let (vocab, catalogs, module, components, resolved, demo): (
        i16,
        Value,
        String,
        Value,
        Value,
        Value,
    ) = sqlx::query_as(
        "SELECT b.vocab, b.catalogs, mo.name, b.components, b.resolved_locals, b.demo
           FROM facade_materializedblok m JOIN facade_blok b ON b.id = m.blok_id
           JOIN facade_module mo ON mo.id = b.module_id
          WHERE m.owner_task_id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!((vocab, module.as_str()), (2, "orkestrator"));
    assert_eq!(catalogs, json!(["ui@1"]));
    let children: Vec<&str> = components[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| child["component"].as_str().unwrap())
        .collect();
    assert_eq!(children, ["local", "query", "subscription", "Box"]);
    assert_eq!(resolved[0]["node"], "Blok[0]/local[0]");
    assert_eq!(resolved[0]["key"], "note");
    assert_eq!(resolved[0]["kind"], "STRING");
    assert_eq!(resolved[0]["persist"], true);
    assert_eq!(demo["args"], json!({"done": 5}));
}

#[tokio::test]
async fn an_inform_shows_a_blok_and_goes_with_its_task() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;

    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({
            "type": "INFORM", "task": task.to_string(), "message": "Halfway there",
            "blok": {"source": "<Blok kind=\"task\" context=\"panel\"><Box/></Blok>", "name": "Progress"},
        })),
        None,
    )
    .await
    .unwrap();
    let shown_events = events(&ctx, task).await;
    let inform = shown_events
        .iter()
        .find(|(kind, ..)| kind == "INFORM")
        .expect("an INFORM event");
    assert_eq!(inform.1.as_deref(), Some("Halfway there"));
    let materialized: i64 = inform.2.as_ref().unwrap()["blok"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        shown(&ctx, materialized)
            .await
            .unwrap()
            .task_role
            .as_deref(),
        Some("INFORM")
    );
    assert_ne!(row(&ctx, task).await.latest_event_kind, "HELD");

    let mut conn = ctx.db.acquire().await.unwrap();
    facade::deletion::delete_tasks(&mut conn, &[task])
        .await
        .unwrap();
    assert!(shown(&ctx, materialized).await.is_none());
    let owned: i64 =
        sqlx::query_scalar("SELECT count(*) FROM facade_blok WHERE owner_task_id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(owned, 0);
}

/// A blok made at run time (`source`, or any blok by `id`) shows only when the task's
/// implementation declares it may and the agent's token grants the scope: an ask needs
/// `dynamic_asks` and `rekuest_dynamic_ask`, an inform `dynamic_informs` and
/// `rekuest_dynamic_inform` (`rekuest_all` grants both).
#[tokio::test]
async fn a_blok_made_at_run_time_needs_the_flag_and_the_scope() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;
    let blok = json!({"source": "<Blok kind=\"task\" context=\"panel\"><Box/></Blok>"});

    let refused = |task: i64| {
        let ctx = &ctx;
        async move {
            let refusals = of_type(queued(ctx, holder).await, "BLOK_REFUSED");
            refusals
                .iter()
                .find(|f| f["task"].as_str() == Some(task.to_string().as_str()))
                .map(|f| f["reason"].as_str().unwrap().to_owned())
        }
    };

    sqlx::query("UPDATE facade_implementation SET dynamic_asks = false WHERE id = $1")
        .bind(workflow)
        .execute(&ctx.db)
        .await
        .unwrap();
    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "HELD", "task": task.to_string(), "blok": blok})),
        None,
    )
    .await
    .unwrap();
    assert_ne!(row(&ctx, task).await.latest_event_kind, "HELD");
    assert!(refused(task).await.unwrap().contains("dynamic_asks"));

    sqlx::query("UPDATE facade_implementation SET dynamic_asks = true WHERE id = $1")
        .bind(workflow)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query("UPDATE facade_agent SET granted_scopes = '[\"rekuest_read\"]' WHERE id = $1")
        .bind(holder)
        .execute(&ctx.db)
        .await
        .unwrap();
    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "HELD", "task": task.to_string(), "blok": blok})),
        None,
    )
    .await
    .unwrap();
    assert_ne!(row(&ctx, task).await.latest_event_kind, "HELD");
    assert!(refused(task).await.unwrap().contains("rekuest_dynamic_ask"));

    sqlx::query(
        "UPDATE facade_agent SET granted_scopes = '[\"rekuest_dynamic_ask\"]' WHERE id = $1",
    )
    .bind(holder)
    .execute(&ctx.db)
    .await
    .unwrap();
    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "HELD", "task": task.to_string(), "blok": blok})),
        None,
    )
    .await
    .unwrap();
    assert_eq!(row(&ctx, task).await.latest_event_kind, "HELD");

    // An inform has its own flag, which the ask's does not stand in for.
    sqlx::query("UPDATE facade_implementation SET dynamic_informs = false WHERE id = $1")
        .bind(workflow)
        .execute(&ctx.db)
        .await
        .unwrap();
    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "INFORM", "task": task.to_string(), "blok": blok})),
        None,
    )
    .await
    .unwrap();
    assert!(refused(task).await.unwrap().contains("dynamic_informs"));
}

/// An ask by key names one of the asks the task's own implementation declares, never another
/// implementation's.
#[tokio::test]
async fn an_ask_by_key_is_one_its_implementation_declares() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (first, workflow) = action(&ctx, holder).await;
    // A second action of the same agent: the first is moved out of the way of its names.
    sqlx::query("UPDATE facade_implementation SET interface = 'pick' WHERE id = $1")
        .bind(workflow)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query("UPDATE facade_action SET key = 'pick' WHERE id = $1")
        .bind(first)
        .execute(&ctx.db)
        .await
        .unwrap();
    let (_, other) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;

    // Any blok will do as the declared one: one a task made is at hand.
    let made = root(&ctx, &desk, workflow, "ASK").await;
    route(&ctx, holder, &frame(json!({"type": "HELD", "task": made.to_string(), "blok": {"source": "<Blok kind=\"task\" context=\"panel\"><Box/></Blok>"}})), None)
        .await
        .unwrap();
    let blok: i64 =
        sqlx::query_scalar("SELECT blok_id FROM facade_materializedblok WHERE owner_task_id = $1")
            .bind(made)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO facade_implementationinteraction (implementation_id, key, role, description, blok_id, created_at, updated_at)
         VALUES ($1, 'asks.pick', 'ASK', 'Pick one.', $2, now(), now())",
    )
    .bind(workflow)
    .bind(blok)
    .execute(&ctx.db)
    .await
    .unwrap();

    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "HELD", "task": task.to_string(), "blok": {"key": "asks.pick"}})),
        None,
    )
    .await
    .unwrap();
    assert_eq!(row(&ctx, task).await.latest_event_kind, "HELD");

    let elsewhere = root(&ctx, &desk, other, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(
            json!({"type": "HELD", "task": elsewhere.to_string(), "blok": {"key": "asks.pick"}}),
        ),
        None,
    )
    .await
    .unwrap();
    assert_ne!(row(&ctx, elsewhere).await.latest_event_kind, "HELD");
    let refusals = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
    assert!(refusals.iter().any(
        |f| f["task"].as_str() == Some(elsewhere.to_string().as_str())
            && f["reason"].as_str().unwrap().contains("declares no ask")
    ));
}

/// An inform by key names one of the informs the task's own implementation declares: an ask of
/// the same key is not one, nor is a blok the agent's app declares.
#[tokio::test]
async fn an_inform_by_key_is_one_its_implementation_declares() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let holder = person.agent(&ctx).await;
    standard_catalog(&ctx, holder).await;
    let (_, workflow) = action(&ctx, holder).await;
    let desk = person.at_a_desk(&ctx).await;

    let made = root(&ctx, &desk, workflow, "ASK").await;
    route(&ctx, holder, &frame(json!({"type": "INFORM", "task": made.to_string(), "blok": {"source": "<Blok kind=\"task\" context=\"panel\"><Box/></Blok>"}})), None)
        .await
        .unwrap();
    let blok: i64 =
        sqlx::query_scalar("SELECT blok_id FROM facade_materializedblok WHERE owner_task_id = $1")
            .bind(made)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO facade_implementationinteraction (implementation_id, key, role, description, blok_id, created_at, updated_at)
         VALUES ($1, 'ui.progress', 'INFORM', 'Progress.', $2, now(), now()),
                ($1, 'ui.pick', 'ASK', 'Pick one.', $2, now(), now())",
    )
    .bind(workflow)
    .bind(blok)
    .execute(&ctx.db)
    .await
    .unwrap();

    let task = root(&ctx, &desk, workflow, "ASK").await;
    route(
        &ctx,
        holder,
        &frame(json!({"type": "INFORM", "task": task.to_string(), "message": "Progress.", "blok": {"key": "ui.progress"}})),
        None,
    )
    .await
    .unwrap();
    assert!(events(&ctx, task)
        .await
        .iter()
        .any(|(kind, ..)| kind == "INFORM"));

    for key in ["ui.pick", "progress_panel"] {
        let task = root(&ctx, &desk, workflow, "ASK").await;
        route(
            &ctx,
            holder,
            &frame(json!({"type": "INFORM", "task": task.to_string(), "blok": {"key": key}})),
            None,
        )
        .await
        .unwrap();
        assert!(!events(&ctx, task)
            .await
            .iter()
            .any(|(kind, ..)| kind == "INFORM"));
        let refusals = of_type(queued(&ctx, holder).await, "BLOK_REFUSED");
        assert!(refusals
            .iter()
            .any(|f| f["task"].as_str() == Some(task.to_string().as_str())
                && f["reason"].as_str().unwrap().contains("declares no inform")));
    }
}

/// The `DECIDED` an allowance wrote on `task`, if nobody was asked for it.
async fn allowed_by(ctx: &Context, task: i64) -> Option<Value> {
    events(ctx, task)
        .await
        .into_iter()
        .filter(|(kind, ..)| kind == "DECIDED")
        .filter_map(|(_, _, value)| value)
        .find(|value| value["auto"] == true && !value["allowance"].is_null())
}

#[tokio::test]
async fn an_approval_remembered_for_the_run_lets_the_rest_of_it_through() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;

    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let first = ask(&ctx, asker, parent, echoing).await;
    let waiting = ask(&ctx, asker, parent, echoing).await;
    assert_eq!(row(&ctx, waiting).await.latest_event_kind, "HELD");

    holds::decide_remembering(
        &ctx,
        &desk,
        &first.to_string(),
        true,
        None,
        None,
        Some(holds::Remember::Run),
    )
    .await
    .unwrap();

    // What already waited for the same answer is released with it.
    let released = row(&ctx, waiting).await;
    assert_eq!(
        (
            released.latest_event_kind.as_str(),
            released.dispatch_attempts
        ),
        ("QUEUED", 1)
    );
    let why = allowed_by(&ctx, waiting)
        .await
        .expect("released by the rule");
    assert_eq!(why["allowance"]["scope"], "run");
    assert!(why["user"].is_null(), "nobody answered for it");

    // What is asked for from now on is never held.
    let later = ask(&ctx, asker, parent, echoing).await;
    let unasked = row(&ctx, later).await;
    assert_ne!(unasked.latest_event_kind, "HELD");
    assert_eq!(unasked.dispatch_attempts, 1);
    assert!(unasked.dispatched_at.is_some());
    assert_eq!(
        allowed_by(&ctx, later).await.expect("it says why")["action"]["name"],
        "Echo"
    );
    assert!(
        events(&ctx, parent)
            .await
            .iter()
            .any(|(kind, _, value)| kind == "DECIDED"
                && value
                    .as_ref()
                    .is_some_and(|v| v["held"] == json!(later.to_string()))),
        "the run is told too"
    );

    // The rule is the run's: the next run asks again.
    let next = root(&ctx, &desk, workflow, "ASK").await;
    let asked_again = ask(&ctx, asker, next, echoing).await;
    assert_eq!(row(&ctx, asked_again).await.latest_event_kind, "HELD");
}

#[tokio::test]
async fn an_action_always_allowed_for_its_asker_still_asks_for_anyone_else() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, other_asker, runner) = (
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
    );
    let (_, workflow) = action(&ctx, asker).await;
    let (_, other_workflow) = action(&ctx, other_asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;

    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;
    holds::decide_remembering(
        &ctx,
        &desk,
        &child.to_string(),
        true,
        None,
        None,
        Some(holds::Remember::Asker),
    )
    .await
    .unwrap();

    // Every later run of theirs: the same asker gets it unasked.
    let next = root(&ctx, &desk, workflow, "ASK").await;
    let unasked = ask(&ctx, asker, next, echoing).await;
    assert_ne!(row(&ctx, unasked).await.latest_event_kind, "HELD");
    assert_eq!(
        allowed_by(&ctx, unasked).await.unwrap()["allowance"]["scope"],
        "always"
    );

    // Another action asking for it is still held.
    let elsewhere = root(&ctx, &desk, other_workflow, "ASK").await;
    let held = ask(&ctx, other_asker, elsewhere, echoing).await;
    assert_eq!(row(&ctx, held).await.latest_event_kind, "HELD");

    // And it is theirs alone: a colleague's run asks.
    let colleague = person.colleague().at_a_desk(&ctx).await;
    let theirs = root(&ctx, &colleague, workflow, "ASK").await;
    let asked = ask(&ctx, asker, theirs, echoing).await;
    assert_eq!(row(&ctx, asked).await.latest_event_kind, "HELD");

    // Whoever asks: one rule covers the other asker as well.
    holds::decide_remembering(
        &ctx,
        &desk,
        &held.to_string(),
        true,
        None,
        None,
        Some(holds::Remember::Always),
    )
    .await
    .unwrap();
    let again = ask(&ctx, other_asker, elsewhere, echoing).await;
    assert_ne!(row(&ctx, again).await.latest_event_kind, "HELD");
}

#[tokio::test]
async fn only_an_approval_of_a_child_is_remembered() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let (asker, runner) = (person.agent(&ctx).await, person.agent(&ctx).await);
    let (_, workflow) = action(&ctx, asker).await;
    let (_, echoing) = action(&ctx, runner).await;
    let desk = person.at_a_desk(&ctx).await;

    let parent = root(&ctx, &desk, workflow, "ASK").await;
    let child = ask(&ctx, asker, parent, echoing).await;
    assert!(matches!(
        holds::decide_remembering(
            &ctx,
            &desk,
            &child.to_string(),
            false,
            None,
            None,
            Some(holds::Remember::Always),
        )
        .await,
        Err(BackendError::Refused(_))
    ));
    assert_eq!(
        row(&ctx, child).await.latest_event_kind,
        "HELD",
        "a refused decision decides nothing"
    );
    assert!(holds::Remember::parse(Some("FOREVER")).is_err());
    assert_eq!(holds::Remember::parse(None).unwrap(), None);
}

/// `holder` as it is placed: its state, and the slot it is (last known) in.
async fn placed(ctx: &Context, holder: i64) -> Option<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT p.state, s.name FROM facade_placement p LEFT JOIN facade_slot s ON s.id = p.slot_id
          WHERE p.agent_id = $1",
    )
    .bind(holder)
    .fetch_optional(&ctx.db)
    .await
    .unwrap()
}

/// `arm.carry(holder, route)` in a workflow: held until the arm is taught the route. Then the arm
/// takes the holder's lock and says where it is; for a person, the server does.
#[tokio::test]
async fn a_carry_waits_for_its_route_and_its_mover_says_where_the_thing_is() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let desk = person.at_a_desk(&ctx).await;
    let [flow, arm, bench, holder] = [
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
    ];
    sqlx::query("UPDATE facade_agent SET kind = 'THING' WHERE id = $1")
        .bind(holder)
        .execute(&ctx.db)
        .await
        .unwrap();
    let space: i64 = sqlx::query_scalar(
        "INSERT INTO facade_space (name, creator_id, organization_id)
         SELECT 'lab', user_id, organization_id FROM facade_agent WHERE id = $1 RETURNING id",
    )
    .bind(bench)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO facade_placement (role, agent_id, space_id) VALUES ('place', $1, $2)")
        .bind(bench)
        .bind(space)
        .execute(&ctx.db)
        .await
        .unwrap();
    let slots: Vec<i64> = sqlx::query_scalar(
        "INSERT INTO facade_slot (name, agent_id, affine_matrix)
         SELECT name, $1, '[[1,0,0,0],[0,1,0,0],[0,0,1,0],[0,0,0,1]]'
           FROM unnest(ARRAY['left', 'right']) name RETURNING id",
    )
    .bind(bench)
    .fetch_all(&ctx.db)
    .await
    .unwrap();

    let (carrying, carry) = action(&ctx, arm).await;
    let parts: Vec<Value> = ["handle", "mover", "source", "target", "thing"]
        .map(|key| json!({"key": key, "kind": "STRING", "nullable": key == "handle" || key == "thing"}))
        .into();
    sqlx::query("UPDATE facade_action SET args = $2 WHERE id = $1")
        .bind(carrying)
        .bind(json!([
            {"key": "thing", "kind": "STRUCTURE", "identifier": "@rekuest/thing", "nullable": false},
            {"key": "route", "kind": "MODEL", "identifier": "@rekuest/trajectory", "nullable": false,
             "children": parts},
        ]))
        .execute(&ctx.db)
        .await
        .unwrap();
    let (_, workflow) = action(&ctx, flow).await;
    let parent = root(&ctx, &desk, workflow, "AUTO").await;
    sqlx::query("UPDATE facade_task SET dependencies = $2 WHERE id = $1")
        .bind(parent)
        .bind(json!({
            "arm": [{"agent": arm.to_string(),
                     "actions": {"carry": {"implementation": carry.to_string(), "dependencies": {}}}}],
            "bench": [{"agent": bench.to_string(), "actions": {}}],
            "holder": [{"agent": holder.to_string(), "actions": {}}],
        }))
        .execute(&ctx.db)
        .await
        .unwrap();
    let ask = || {
        frame(json!({
            "type": "ASSIGN_REQUEST", "parent": parent.to_string(),
            "dependency": "arm", "method": "carry",
            "args": {"thing": {"__identifier": "@rekuest/thing", "object": "holder"},
                     "route": {"mover": "arm", "source": "bench.left", "target": "bench.right"}},
        }))
    };
    let carried = async |request: AgentFrame| -> i64 {
        match route(&ctx, flow, &request, None).await.unwrap() {
            Some(ToAgent::AssignResponse {
                task: Some(task), ..
            }) => task.parse().unwrap(),
            other => panic!("{other:?}"),
        }
    };

    // Untaught: it waits, and nothing is sent.
    let first = carried(ask()).await;
    facade::persist::reconcile::dispatch_due_tasks(&ctx, 100)
        .await
        .unwrap();
    assert_eq!(row(&ctx, first).await.latest_event_kind, "HELD");
    assert!(taken(&ctx, arm).await.is_empty());
    assert_eq!(placed(&ctx, holder).await, None);

    // Taught, but the arm is not as it was then, or the holder is too big: it waits on. Other
    // tests sweep this database too, so one reason is there before the other goes.
    let waits_on = async |why: &str| {
        facade::persist::reconcile::release_met(&ctx, 100)
            .await
            .unwrap();
        assert!(taken(&ctx, arm).await.is_empty(), "{why}");
    };
    sqlx::query(
        "INSERT INTO facade_taughtroute (handle, mover_id, from_slot_id, to_slot_id, conditions)
         VALUES ('left to right', $1, $2, $3, $4)",
    )
    .bind(arm)
    .bind(slots[0])
    .bind(slots[1])
    .bind(json!({"state": [{"state": "Arm", "path": "/gripper", "operator": "EQUALS", "value": true}]}))
    .execute(&ctx.db)
    .await
    .unwrap();
    waits_on("the arm is not as it was").await;
    for (table, id, extent) in [
        ("facade_agent", holder, "[0.2, 0.1, 0.1]"),
        ("facade_slot", slots[1], "[0.1, 0.1, 0.1]"),
    ] {
        sqlx::query(&format!(
            "UPDATE {table} SET extent = $2::jsonb WHERE id = $1"
        ))
        .bind(id)
        .bind(extent)
        .execute(&ctx.db)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE facade_taughtroute SET conditions = NULL WHERE mover_id = $1")
        .bind(arm)
        .execute(&ctx.db)
        .await
        .unwrap();
    waits_on("the holder is too big").await;
    sqlx::query("UPDATE facade_slot SET extent = NULL WHERE id = $1")
        .bind(slots[1])
        .execute(&ctx.db)
        .await
        .unwrap();
    facade::persist::reconcile::release_met(&ctx, 100)
        .await
        .unwrap();
    let sent = taken(&ctx, arm).await;
    assert_eq!(sent[0]["args"]["route"]["handle"], "left to right");
    assert_eq!(sent[0]["args"]["thing"]["object"], holder.to_string());

    let report = async |task: i64, kind: &str| {
        let mut body = json!({"type": kind, "task": task.to_string()});
        if kind == "FAILED" {
            body["error"] = json!("dropped");
        }
        route(&ctx, arm, &frame(body), None).await.unwrap();
    };
    let request = async |by: i64, task: i64, locks: Value| {
        let body = json!({"type": "REQUEST_LOCKS", "task": task.to_string(), "locks": locks});
        let request = frame(body);
        route(&ctx, by, &request, None).await.unwrap();
        request.id
    };
    let answered = async |by: i64| {
        let answer = taken(&ctx, by).await.pop().unwrap();
        assert_eq!(answer["type"], "LOCKS_RESPONSE");
        answer["error"].as_str().map(str::to_owned)
    };
    let asking =
        async |task: i64, locks: Value| (request(arm, task, locks).await, answered(arm).await);
    let in_the_way = async |task: i64| -> Option<String> {
        sqlx::query_scalar("SELECT waiting_for ->> 'why' FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap()
    };
    let lock = async |task: i64| {
        let locks = json!([{"agent": holder.to_string(), "key": "moving"},
                           {"slot": slots[0].to_string()}, {"slot": slots[1].to_string()}]);
        asking(task, locks).await.1
    };
    let say_at = async |task: i64, state: &str, slot: &str| {
        let body = json!({"type": "PLACEMENT", "task": task.to_string(), "state": state,
                          "thing": holder.to_string(), "slot": slot});
        route(&ctx, arm, &frame(body), None).await.unwrap();
    };
    let (left, right) = (slots[0].to_string(), slots[1].to_string());
    let say = async |task: i64, state: &str| say_at(task, state, &right).await;
    let locked = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM facade_lock WHERE agent_id = ANY($1)")
            .bind([holder, bench])
            .fetch_one(&ctx.db)
            .await
            .unwrap()
    };
    let put_back = async || {
        sqlx::query(
            "UPDATE facade_placement SET state = 'PLACED', slot_id = $2, on_id = $3 WHERE agent_id = $1",
        )
        .bind(holder)
        .bind(slots[0])
        .bind(bench)
        .execute(&ctx.db)
        .await
        .unwrap();
    };
    let at = |state: &str, slot: &str| Some((state.to_owned(), Some(slot.to_owned())));
    report(first, "STARTED").await;
    // Without the lock nobody believes it.
    say(first, "MOVING").await;
    assert_eq!(placed(&ctx, holder).await, None);
    assert_eq!(lock(first).await, None);
    assert_eq!(locked().await, 3);
    say(first, "MOVING").await;
    assert_eq!(placed(&ctx, holder).await, at("MOVING", "left"));
    say(first, "PLACED").await;
    assert_eq!(placed(&ctx, holder).await, at("PLACED", "right"));
    report(first, "COMPLETED").await;
    assert_eq!(locked().await, 0);

    // The holder is not where the route starts: held, until somebody put it back.
    let second = carried(ask()).await;
    facade::persist::reconcile::dispatch_due_tasks(&ctx, 100)
        .await
        .unwrap();
    assert_eq!(row(&ctx, second).await.latest_event_kind, "HELD");
    put_back().await;
    facade::persist::reconcile::release_met(&ctx, 100)
        .await
        .unwrap();
    // It fails on the way, and nobody knows where the holder is.
    report(second, "STARTED").await;
    assert_eq!(lock(second).await, None);
    say(second, "MOVING").await;
    report(second, "FAILED").await;
    assert_eq!(placed(&ctx, holder).await, at("UNSURE", "left"));
    assert_eq!(locked().await, 0);
    // So a person is asked. Put back, the arm gets it once more, as a task of its own that ends
    // for the carry: this one fails before it moved anything.
    let settle = async |task: i64, outcome: Outcome| {
        assert_eq!(row(&ctx, task).await.latest_event_kind, "HELD");
        facade::halfway::settle(&ctx, &desk, task, outcome)
            .await
            .unwrap();
    };
    taken(&ctx, arm).await;
    settle(second, Outcome::Again).await;
    assert_eq!(placed(&ctx, holder).await, at("PLACED", "left"));
    let sent = taken(&ctx, arm).await;
    let assign = sent
        .iter()
        .find(|frame| {
            frame["type"] == "ASSIGN"
                && frame["parent"].as_str().and_then(|p| p.parse().ok()) == Some(second)
        })
        .unwrap();
    let again: i64 = assign["task"].as_str().unwrap().parse().unwrap();
    assert_ne!(again, second);
    report(second, "FAILED").await; // sent again: of the past
    assert_eq!(row(&ctx, second).await.latest_event_kind, "DECIDED");
    report(again, "STARTED").await;
    report(again, "FAILED").await;
    assert_eq!(row(&ctx, second).await.latest_event_kind, "FAILED");

    // In two steps, by way of its gripper: the source is free while it carries. It fails with the
    // holder in its gripper, which is where it was last seen.
    sqlx::query("INSERT INTO facade_slot (name, agent_id, anchor) VALUES ('gripper', $1, 'tcp')")
        .bind(arm)
        .execute(&ctx.db)
        .await
        .unwrap();
    let (moving, grip) = (
        json!({"agent": holder.to_string(), "key": "moving"}),
        json!({"slot": "self.gripper"}),
    );
    let two = carried(ask()).await;
    taken(&ctx, arm).await;
    report(two, "STARTED").await;
    let all = json!([moving, {"slot": left}, grip]);
    let taking = request(arm, two, all).await;
    assert!(taken(&ctx, arm).await.is_empty());
    let homeless = in_the_way(two).await.unwrap();
    assert!(homeless.contains("is in no room yet"), "{homeless}");
    sqlx::query("INSERT INTO facade_placement (role, agent_id, space_id) VALUES ('place', $1, $2)")
        .bind(arm)
        .bind(space)
        .execute(&ctx.db)
        .await
        .unwrap();
    // Placed, the arm has moved: what it was taught is taught again.
    sqlx::query("UPDATE facade_taughtroute SET taught_at = now() WHERE mover_id = $1")
        .bind(arm)
        .execute(&ctx.db)
        .await
        .unwrap();
    facade::locks::look_again(&ctx).await.unwrap();
    assert_eq!(answered(arm).await, None);
    say_at(two, "MOVING", "self.gripper").await;
    assert_eq!(placed(&ctx, holder).await, at("MOVING", "left"));
    say_at(two, "PLACED", "self.gripper").await;
    assert_eq!(asking(two, json!([moving, grip])).await.1, None);
    let back = json!({"type": "REQUEST_UNLOCK", "task": two.to_string(), "request": taking});
    route(&ctx, arm, &frame(back), None).await.unwrap();
    assert_eq!(locked().await, 1);
    assert_eq!(asking(two, json!([{"slot": right}])).await.1, None);
    assert_eq!(placed(&ctx, holder).await, at("PLACED", "gripper"));
    report(two, "FAILED").await;
    assert_eq!(placed(&ctx, holder).await, at("UNSURE", "gripper"));
    assert_eq!(locked().await, 0);
    settle(two, Outcome::There).await;
    assert_eq!(placed(&ctx, holder).await, at("PLACED", "right"));
    assert_eq!(row(&ctx, two).await.latest_event_kind, "COMPLETED");
    put_back().await;

    // The run keeps the holder, and two of its carries borrow it, one after the other.
    let has_it = async || -> Option<i64> {
        sqlx::query_scalar("SELECT hold_by_id FROM facade_lock WHERE agent_id = $1")
            .bind(holder)
            .fetch_optional(&ctx.db)
            .await
            .unwrap()
    };
    taken(&ctx, flow).await;
    let keep = json!([{"dependency": "holder", "key": "moving"}]);
    let keeping = request(flow, parent, keep).await;
    assert_eq!(answered(flow).await, None);
    let pair = [carried(ask()).await, carried(ask()).await];
    facade::persist::reconcile::dispatch_due_tasks(&ctx, 100)
        .await
        .unwrap();
    for task in pair {
        report(task, "STARTED").await;
    }
    taken(&ctx, arm).await;
    assert_eq!(lock(pair[0]).await, None);
    let both = json!([moving, {"slot": left}, {"slot": right}]);
    request(arm, pair[1], both).await;
    assert!(taken(&ctx, arm).await.is_empty());
    assert_eq!(has_it().await, Some(pair[0]));
    say(pair[0], "MOVING").await;
    say(pair[0], "PLACED").await;
    report(pair[0], "COMPLETED").await;
    // It is the run's again, and no more where the second one fetches it.
    assert_eq!(has_it().await, Some(parent));
    let why = in_the_way(pair[1]).await.unwrap();
    assert!(why.contains("put it there"), "{why}");
    put_back().await;
    facade::locks::look_again(&ctx).await.unwrap();
    assert_eq!(answered(arm).await, None);
    assert_eq!(has_it().await, Some(pair[1]));
    report(pair[1], "COMPLETED").await;
    let back = json!({"type": "REQUEST_UNLOCK", "task": parent.to_string(), "request": keeping});
    route(&ctx, flow, &frame(back), None).await.unwrap();
    assert_eq!(locked().await, 0);

    // The route goes stale, the person does the next one by hand, and is the arm from then on.
    sqlx::query("DELETE FROM facade_taughtroute WHERE mover_id = $1")
        .bind(arm)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO facade_dependency (key, action_demands, state_demands, auto_resolvable, optional, implementation_id)
         SELECT 'arm', jsonb_build_array(jsonb_build_object('key', 'carry', 'demand', jsonb_build_object('key', 'carry'),
                    'definition', jsonb_build_object('key', 'carry', 'name', 'Carry', 'kind', 'FUNCTION', 'args', args))),
                '[]', false, false, $1 FROM facade_action WHERE id = $2",
    )
    .bind(workflow)
    .bind(carrying)
    .execute(&ctx.db)
    .await
    .unwrap();
    let me = facade::registration::ensure_agent(
        &ctx.db,
        desk.client,
        desk.user,
        desk.organization.unwrap(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE facade_agent SET kind = 'HUMAN' WHERE id = $1")
        .bind(me)
        .execute(&ctx.db)
        .await
        .unwrap();
    let mine = async |task: i64| -> (i64, String, Value) {
        sqlx::query_as("SELECT agent_id, latest_event_kind, args FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap()
    };
    // Only that move: the next one waits for the arm again.
    let mut third = 0;
    for rest in [false, true] {
        third = carried(ask()).await;
        facade::persist::reconcile::dispatch_due_tasks(&ctx, 100)
            .await
            .unwrap();
        let (by, kind, _) = mine(third).await;
        assert_eq!((by, kind.as_str()), (arm, "HELD"));
        facade::takeover::take_over(&ctx, &desk, third, rest)
            .await
            .unwrap();
        let (by, kind, args) = mine(third).await;
        assert_eq!((by, kind.as_str()), (me, "QUEUED"));
        assert!(args["route"]["handle"].as_str().unwrap().contains(" → "));
    }
    let done = facade::human::HumanReport::Complete {
        returns: Default::default(),
    };
    facade::human::report(&ctx, desk.user, desk.organization.unwrap(), third, &done)
        .await
        .unwrap();
    assert_eq!(placed(&ctx, holder).await, at("PLACED", "right"));
    assert_eq!(locked().await, 0);
    put_back().await;
    assert_eq!(mine(carried(ask()).await).await.0, me);
}

/// `racks.free()` and `racks.of(holder)`: the server picks the place when the arm sets off, no two
/// moves the same one, and waits when there is none.
#[tokio::test]
async fn a_free_place_is_picked_once_and_a_thing_is_fetched_from_where_it_is() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let desk = person.at_a_desk(&ctx).await;
    let [flow, arm, bench, first, second, racked] = [
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
        person.agent(&ctx).await,
    ];
    let things = [first, second, racked];
    sqlx::query("UPDATE facade_agent SET kind = 'THING' WHERE id = ANY($1)")
        .bind(things)
        .execute(&ctx.db)
        .await
        .unwrap();
    let space: i64 = sqlx::query_scalar(
        "INSERT INTO facade_space (name, creator_id, organization_id)
         SELECT 'lab', user_id, organization_id FROM facade_agent WHERE id = $1 RETURNING id",
    )
    .bind(bench)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO facade_placement (role, agent_id, space_id) VALUES ('place', $1, $2)")
        .bind(bench)
        .bind(space)
        .execute(&ctx.db)
        .await
        .unwrap();
    let mut slots = std::collections::HashMap::new();
    for name in ["one", "two", "desk", "positions[0]", "positions[1]"] {
        let slot: i64 = sqlx::query_scalar(
            "INSERT INTO facade_slot (name, agent_id, affine_matrix)
             VALUES ($2, $1, '[[1,0,0,0],[0,1,0,0],[0,0,1,0],[0,0,0,1]]') RETURNING id",
        )
        .bind(bench)
        .bind(name)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
        slots.insert(name, slot);
    }
    for (thing, slot) in things.iter().zip(["one", "two", "positions[0]"]) {
        let mut conn = ctx.db.acquire().await.unwrap();
        facade::things::put_in_slot(&mut conn, *thing, slots[slot], None)
            .await
            .unwrap()
            .unwrap();
    }
    for (from, to) in [
        ("one", "positions[0]"),
        ("one", "positions[1]"),
        ("two", "positions[0]"),
        ("two", "positions[1]"),
        ("positions[0]", "desk"),
    ] {
        sqlx::query(
            "INSERT INTO facade_taughtroute (handle, mover_id, from_slot_id, to_slot_id)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(format!("{from} to {to}"))
        .bind(arm)
        .bind(slots[from])
        .bind(slots[to])
        .execute(&ctx.db)
        .await
        .unwrap();
    }
    let (carrying, carry) = action(&ctx, arm).await;
    let parts = ["handle", "mover", "source", "target"]
        .map(|key| json!({"key": key, "kind": "STRING", "nullable": key == "handle"}));
    sqlx::query("UPDATE facade_action SET args = $2 WHERE id = $1")
        .bind(carrying)
        .bind(json!([
            {"key": "thing", "kind": "STRUCTURE", "identifier": "@rekuest/thing", "nullable": false},
            {"key": "route", "kind": "MODEL", "identifier": "@rekuest/trajectory", "nullable": false,
             "children": parts},
        ]))
        .execute(&ctx.db)
        .await
        .unwrap();
    let (_, workflow) = action(&ctx, flow).await;
    let parent = root(&ctx, &desk, workflow, "AUTO").await;
    let bound = |agent: i64| json!([{"agent": agent.to_string(), "actions": {}}]);
    // The workflow's `rack` is what this bench calls `positions`.
    sqlx::query("UPDATE facade_task SET dependencies = $2 WHERE id = $1")
        .bind(parent)
        .bind(json!({
            "arm": [{"agent": arm.to_string(),
                     "actions": {"carry": {"implementation": carry.to_string(), "dependencies": {}}}}],
            "bench": [{"agent": bench.to_string(), "actions": {}, "names": {"slots": {"rack": "positions"}}}],
            "first": bound(first), "second": bound(second), "racked": bound(racked),
        }))
        .execute(&ctx.db)
        .await
        .unwrap();
    let ask = async |thing: &str, source: &str, target: &str| -> i64 {
        let request = frame(json!({
            "type": "ASSIGN_REQUEST", "parent": parent.to_string(),
            "dependency": "arm", "method": "carry",
            "args": {"thing": {"__identifier": "@rekuest/thing", "object": thing},
                     "route": {"mover": "arm", "source": source, "target": target}},
        }));
        match route(&ctx, flow, &request, None).await.unwrap() {
            Some(ToAgent::AssignResponse {
                task: Some(task), ..
            }) => task.parse().unwrap(),
            other => panic!("{other:?}"),
        }
    };
    let handle = async |task: i64| -> Option<String> {
        sqlx::query_scalar("SELECT args -> 'route' ->> 'handle' FROM facade_task WHERE id = $1")
            .bind(task)
            .fetch_one(&ctx.db)
            .await
            .unwrap()
    };

    let one = ask("first", "bench.one", "bench.rack[*]").await;
    let two = ask("second", "bench.two", "bench.rack[*]").await;
    let out = ask("racked", "bench.rack[*]", "bench.desk").await;
    facade::persist::reconcile::dispatch_due_tasks(&ctx, 100)
        .await
        .unwrap();
    assert_eq!(handle(one).await.as_deref(), Some("one to positions[1]"));
    assert_eq!(
        (handle(two).await, row(&ctx, two).await.latest_event_kind),
        (None, "HELD".to_owned()),
        "the last place is taken, though nothing is in it yet"
    );
    assert_eq!(handle(out).await.as_deref(), Some("positions[0] to desk"));
}

/// A run does not start before its routes are taught, nor waits for that. A person needs no
/// teaching, and a route may be optional.
#[tokio::test]
async fn an_untaught_route_refuses_the_start() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let desk = person.at_a_desk(&ctx).await;
    let [flow, arm] = [person.agent(&ctx).await, person.agent(&ctx).await];
    let mut slots = vec![];
    for name in ["a", "b"] {
        let slot: i64 = sqlx::query_scalar(
            "INSERT INTO facade_slot (name, agent_id, affine_matrix)
             VALUES ($2, $1, '[[1,0,0,0],[0,1,0,0],[0,0,1,0],[0,0,0,1]]') RETURNING id",
        )
        .bind(arm)
        .bind(name)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
        slots.push(slot);
    }
    let (_, workflow) = action(&ctx, flow).await;
    sqlx::query(
        "INSERT INTO facade_dependency (key, action_demands, state_demands, auto_resolvable, optional, implementation_id)
         VALUES ('arm', '[]', '[]', false, false, $1)",
    )
    .bind(workflow)
    .execute(&ctx.db)
    .await
    .unwrap();
    let declare = async |optional: bool| {
        sqlx::query("UPDATE facade_implementation SET routes = $2 WHERE id = $1")
            .bind(workflow)
            .bind(
                json!([{"key": "way", "mover": "arm", "source": "arm.a", "target": "arm.b",
                          "optional": optional}]),
            )
            .execute(&ctx.db)
            .await
            .unwrap();
    };
    let start = async || {
        let input = AssignInput {
            dependencies: Some(vec![backend::ResolvedDependencyInput {
                key: "arm".into(),
                auto_resolve: false,
                mapped_agents: vec![backend::MappedAgentInput {
                    key: "arm".into(),
                    agent: arm.to_string(),
                    ..Default::default()
                }],
            }]),
            ..echo(workflow, 1)
        };
        backend::assign_with_status(&ctx, &desk, &input, AssignOrigin::default())
            .await
            .map_err(|e| e.to_string())
    };
    let kind = async |kind: &str| {
        sqlx::query("UPDATE facade_agent SET kind = $2 WHERE id = $1")
            .bind(arm)
            .bind(kind)
            .execute(&ctx.db)
            .await
            .unwrap();
    };

    declare(false).await;
    let refused = start().await.unwrap_err();
    assert!(refused.contains("arm.a → arm.b"), "{refused}");
    let bound = json!({"arm": [{"agent": arm.to_string(), "actions": {}}]});
    let was: String = sqlx::query_scalar("SELECT kind FROM facade_agent WHERE id = $1")
        .bind(arm)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    kind("HUMAN").await;
    let missing = facade::routes::missing(&ctx.db, workflow, flow, &bound).await;
    assert_eq!(missing.unwrap(), Vec::<String>::new());
    kind(&was).await;

    declare(true).await;
    start().await.unwrap();
    declare(false).await;
    sqlx::query(
        "INSERT INTO facade_taughtroute (handle, mover_id, from_slot_id, to_slot_id)
         VALUES ('a to b', $1, $2, $3)",
    )
    .bind(arm)
    .bind(slots[0])
    .bind(slots[1])
    .execute(&ctx.db)
    .await
    .unwrap();
    start().await.unwrap();
}

/// A task borrows another agent's lock: that agent is asked and answers. A task the server gave
/// up on keeps it, until a person sees that nothing moves.
#[tokio::test]
async fn a_lock_of_another_agent_is_asked_for_and_outlives_a_lost_task() {
    let Some(ctx) = context().await else { return };
    let person = Person::new();
    let desk = person.at_a_desk(&ctx).await;
    let [arm, scope] = [person.agent(&ctx).await, person.agent(&ctx).await];
    sqlx::query("UPDATE facade_agent SET features = '[\"locks\"]' WHERE id = $1")
        .bind(scope)
        .execute(&ctx.db)
        .await
        .unwrap();
    let motion: i64 = sqlx::query_scalar(
        "INSERT INTO facade_lock (agent_id, key) VALUES ($1, 'motion') RETURNING id",
    )
    .bind(scope)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    let (_, load) = action(&ctx, arm).await;
    let task = root(&ctx, &desk, load, "AUTO").await;
    sqlx::query("UPDATE facade_task SET dependencies = $2, picked_up_at = now() WHERE id = $1")
        .bind(task)
        .bind(json!({"scope": [{"agent": scope.to_string(), "actions": {}}]}))
        .execute(&ctx.db)
        .await
        .unwrap();
    let say = async |agent: i64, body: Value| {
        route(&ctx, agent, &frame(body), None).await.unwrap();
    };
    let holder = async || -> Option<i64> {
        sqlx::query_scalar("SELECT hold_by_id FROM facade_lock WHERE id = $1")
            .bind(motion)
            .fetch_one(&ctx.db)
            .await
            .unwrap()
    };

    let id = task.to_string();
    say(
        arm,
        json!({"type": "REQUEST_LOCKS", "task": id,
               "locks": [{"dependency": "scope", "key": "motion"}]}),
    )
    .await;
    let asked = queued(&ctx, scope).await.pop().unwrap();
    assert_eq!(
        (&asked["type"], &asked["key"], &asked["task"]),
        (&json!("REQUEST_LOCK"), &json!("motion"), &json!(id))
    );
    assert_eq!(holder().await, None);
    say(scope, json!({"type": "LOCK", "key": "motion", "task": id})).await;
    let answer = queued(&ctx, arm).await.pop().unwrap();
    assert_eq!(answer["type"], "LOCKS_RESPONSE");
    assert_eq!(holder().await, Some(task));

    facade::persist::transitions::finalize_lost(&ctx, task, "gone", true, None, false)
        .await
        .unwrap();
    assert_eq!(holder().await, Some(task));
    assert!(facade::locks::break_lock(&ctx, &desk, motion, false)
        .await
        .is_err());
    facade::locks::break_lock(&ctx, &desk, motion, true)
        .await
        .unwrap();
    let told = queued(&ctx, scope).await.pop().unwrap();
    assert_eq!(told["type"], "REQUEST_UNLOCK");
    // Free once the agent says so.
    say(
        scope,
        json!({"type": "UNLOCK", "key": "motion", "task": id}),
    )
    .await;
    assert_eq!(holder().await, None);
}
