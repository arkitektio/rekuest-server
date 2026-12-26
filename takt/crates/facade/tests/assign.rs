//! Assign, control and guards against a database the Python server migrated: the
//! idempotency of an assign (a concurrent duplicate included), control ownership and its
//! escalation columns, and a workflow's guard. Needs
//! `TAKT_TEST_DATABASE_URL` and `TAKT_TEST_REDIS_URL` (`eval "$(scripts/test-db.sh)"`).

use std::sync::Arc;

use authentikate::base_models::StaticToken;
use chrono::{DateTime, Utc};
use facade::backend::{self, AssignInput, AssignOrigin, BackendError, Control};
use facade::caller_context::CallerContext;
use facade::consumers::agent_protocol::child_mirrors;
use facade::consumers::connections::Connections;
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

/// A live agent (through the real token expansion and `ensure_agent`) in its own organization,
/// or in `organization` when given.
async fn agent(ctx: &Context, organization: Option<&str>) -> i64 {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let org = organization.map_or(format!("o-{unique}"), str::to_owned);
    let spec: StaticToken = serde_json::from_value(json!({
        "sub": format!("s-{unique}"), "iss": "assign-tests", "org": org,
        "client_id": format!("c-{unique}"), "client_app": format!("a-{unique}"), "client_release": "1",
    }))
    .unwrap();
    let token = spec.to_token(Utc::now(), "raw");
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
    // A test agent is granted everything: the run-time gates are tested on their own.
    sqlx::query("UPDATE facade_agent SET connected = true, last_seen = now(), granted_scopes = '[\"rekuest_all\"]' WHERE id = $1")
        .bind(agent)
        .execute(&ctx.db)
        .await
        .unwrap();
    agent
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

async fn principal(ctx: &Context, agent: i64) -> CallerContext {
    CallerContext::from_agent(&ctx.db, agent, vec![])
        .await
        .unwrap()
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

fn echo(implementation: i64, x: i64, reference: Option<&str>) -> AssignInput {
    AssignInput {
        implementation: Some(implementation.to_string()),
        args: json!({"x": x}).as_object().unwrap().clone(),
        reference: reference.map(str::to_owned),
        ..AssignInput::default()
    }
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    latest_event_kind: String,
    latest_instruct_kind: String,
    is_done: bool,
    dispatched_at: Option<DateTime<Utc>>,
    dispatch_attempts: i16,
    interrupt_at: Option<DateTime<Utc>>,
    root_id: Option<i64>,
    parent_step: Option<i64>,
    caller_id: Option<i64>,
    args_hash: Option<String>,
    revision: i64,
    action_id: i64,
}

async fn row(ctx: &Context, task: i64) -> Row {
    sqlx::query_as(
        "SELECT latest_event_kind, latest_instruct_kind, is_done, dispatched_at, dispatch_attempts,
                interrupt_at, root_id, parent_step, caller_id, args_hash, revision, action_id
           FROM facade_task WHERE id = $1",
    )
    .bind(task)
    .fetch_one(&ctx.db)
    .await
    .unwrap()
}

async fn events(ctx: &Context, task: i64) -> Vec<(String, Option<String>)> {
    sqlx::query_as("SELECT kind, message FROM facade_taskevent WHERE task_id = $1 ORDER BY id")
        .bind(task)
        .fetch_all(&ctx.db)
        .await
        .unwrap()
}

async fn instructs(ctx: &Context, task: i64) -> Vec<(String, Option<i64>)> {
    sqlx::query_as("SELECT kind, caller_id FROM facade_taskinstruct WHERE task_id = $1 ORDER BY id")
        .bind(task)
        .fetch_all(&ctx.db)
        .await
        .unwrap()
}

/// An action taking one lens, implemented by `agents` in that order with `fits` on each, and each
/// agent with `memory_mib` to test it against.
async fn fitting_action(ctx: &Context, agents: &[(i64, Option<i64>)]) -> i64 {
    let (first, _) = agents[0];
    let (action, implementation) = action(ctx, first).await;
    sqlx::query("UPDATE facade_action SET args = $2 WHERE id = $1")
        .bind(action)
        .bind(
            json!([{"key": "image", "kind": "STRUCTURE", "identifier": "@mikro/arraylens",
                      "nullable": false, "effects": [], "validators": []}]),
        )
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO facade_argport (action_id, index, key, key_path, kind, identifier, nullable)
         VALUES ($1, 0, 'image', 'image', 'STRUCTURE', '@mikro/arraylens', false)",
    )
    .bind(action)
    .execute(&ctx.db)
    .await
    .unwrap();
    for (index, (agent, memory)) in agents.iter().enumerate() {
        let implementation = if index == 0 {
            implementation
        } else {
            sqlx::query_scalar(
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
            .unwrap()
        };
        if let Some(memory) = memory {
            sqlx::query("UPDATE facade_agent SET hardware = $2 WHERE id = $1")
                .bind(agent)
                .bind(json!({"memory_mib": memory}))
                .execute(&ctx.db)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO facade_implementationfit (implementation_id, port_key, compiled_jsonpath, call, source)
                 VALUES ($1, 'image', '$.\"@mikro/size\" < $agent.memory_mib', '{}', 'size < memory')",
            )
            .bind(implementation)
            .execute(&ctx.db)
            .await
            .unwrap();
        }
    }
    action
}

async fn describe(ctx: &Context, agent: i64, object: &str, size: i64) {
    sqlx::query(
        "INSERT INTO facade_objectdescriptors (organization_id, identifier, object, descriptors, updated_at)
         SELECT a.organization_id, '@mikro/arraylens', $2, $3, now() FROM facade_agent a WHERE a.id = $1",
    )
    .bind(agent)
    .bind(object)
    .bind(json!({"@mikro/size": size}))
    .execute(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_action_goes_to_the_least_busy_agent_it_fits() {
    let Some(ctx) = context().await else { return };
    let org = format!("o-{}", uuid::Uuid::new_v4().simple());
    let small = agent(&ctx, Some(&org)).await;
    let big = agent(&ctx, Some(&org)).await;
    let action = fitting_action(&ctx, &[(small, Some(100)), (big, Some(10_000))]).await;
    let caller = principal(&ctx, small).await;
    let assign = |object: &str| AssignInput {
        action: Some(action.to_string()),
        args: json!({"image": {"__identifier": "@mikro/arraylens", "object": object}})
            .as_object()
            .unwrap()
            .clone(),
        ..AssignInput::default()
    };
    let agent_of = |task: i64| {
        let db = ctx.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT agent_id FROM facade_task WHERE id = $1")
                .bind(task)
                .fetch_one(&db)
                .await
                .unwrap()
        }
    };

    describe(&ctx, small, "fits-both", 50).await;
    describe(&ctx, small, "fits-big", 5_000).await;
    describe(&ctx, small, "fits-neither", 50_000).await;

    // Every task stays open, so each one makes its agent busier. What fits comes first.
    for (object, expected) in [
        ("fits-big", big),
        ("fits-both", small),
        ("fits-big", big),
        ("undescribed", small),
    ] {
        let assigned =
            backend::assign_with_status(&ctx, &caller, &assign(object), AssignOrigin::default())
                .await
                .unwrap();
        assert_eq!(agent_of(assigned.task).await, expected, "{object}");
    }

    let refused = backend::assign_with_status(
        &ctx,
        &caller,
        &assign("fits-neither"),
        AssignOrigin::default(),
    )
    .await
    .unwrap_err();
    assert!(refused.to_string().contains("size < memory"), "{refused}");
}

/// A stateful action reads or changes the state of the agent that runs it, so an assign names
/// that agent: also when one agent alone offers the action.
#[tokio::test]
async fn a_stateful_action_is_assigned_to_a_named_agent() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (stateful, implementation) = action(&ctx, executor).await;
    let hash: String =
        sqlx::query_scalar("UPDATE facade_action SET stateful = true WHERE id = $1 RETURNING hash")
            .bind(stateful)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    let caller = principal(&ctx, executor).await;
    let args = json!({"x": 1}).as_object().unwrap().clone();

    for by_itself in [
        AssignInput {
            action: Some(stateful.to_string()),
            args: args.clone(),
            ..AssignInput::default()
        },
        AssignInput {
            action_hash: Some(hash),
            args: args.clone(),
            ..AssignInput::default()
        },
    ] {
        let refused =
            backend::assign_with_status(&ctx, &caller, &by_itself, AssignOrigin::default())
                .await
                .unwrap_err();
        assert!(
            refused
                .to_string()
                .contains("A stateful action is assigned to a named agent"),
            "{refused}"
        );
    }

    // Named: by its implementation, or as "this action, on that agent".
    for named in [
        AssignInput {
            implementation: Some(implementation.to_string()),
            args: args.clone(),
            ..AssignInput::default()
        },
        AssignInput {
            action: Some(stateful.to_string()),
            agent: Some(executor.to_string()),
            args: args.clone(),
            ..AssignInput::default()
        },
    ] {
        let assigned = backend::assign_with_status(&ctx, &caller, &named, AssignOrigin::default())
            .await
            .unwrap();
        let ran: i64 =
            sqlx::query_scalar("SELECT implementation_id FROM facade_task WHERE id = $1")
                .bind(assigned.task)
                .fetch_one(&ctx.db)
                .await
                .unwrap();
        assert_eq!(ran, implementation);
    }
    let other = agent(&ctx, None).await;
    let elsewhere = AssignInput {
        action: Some(stateful.to_string()),
        agent: Some(other.to_string()),
        args,
        ..AssignInput::default()
    };
    let refused = backend::assign_with_status(&ctx, &caller, &elsewhere, AssignOrigin::default())
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("has no implementation of"),
        "{refused}"
    );
}

#[tokio::test]
async fn an_assign_is_persisted_dispatched_once_and_deduped() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let reference = uuid::Uuid::new_v4().to_string();

    let first = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 3, Some(&reference)),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert!(first.created);
    assert_eq!(first.reference, reference);
    let task = row(&ctx, first.task).await;
    assert_eq!(
        (
            task.latest_event_kind.as_str(),
            task.latest_instruct_kind.as_str(),
            task.is_done,
            task.dispatch_attempts,
            task.revision
        ),
        ("QUEUED", "ASSIGN", false, 1, 1)
    );
    assert!(task.dispatched_at.is_some() && task.caller_id.is_some());
    // python: hashlib.sha256(b'{"x":3}').hexdigest()
    assert_eq!(
        task.args_hash.as_deref(),
        Some("54afd0d590e6b277d9cd1ce46e5480f683682e43b6b480f7d24906d9e935e44c")
    );

    let frames = queued(&ctx, executor).await;
    assert_eq!(frames.len(), 1, "{frames:?}");
    let assign = &frames[0];
    assert_eq!(assign["type"], "ASSIGN");
    assert_eq!(assign["task"], first.task.to_string());
    assert_eq!(assign["args"], json!({"x": 3}));
    assert_eq!(assign["user"], principal.user_sub);
    let token = assign["token"].as_str().expect("a provenance token");
    let (header, claims) = ctx
        .settings
        .instance_key
        .as_ref()
        .unwrap()
        .verify_jwt(token)
        .unwrap();
    assert_eq!(header["alg"], "Ed25519");
    assert_eq!(claims["tsk"], first.task.to_string());
    assert_eq!(claims["rtk"], first.task.to_string());
    assert_eq!(claims["aud"], json!(["mikro"]));
    assert_eq!(claims["ahs"], json!(task.args_hash));
    assert_eq!(claims["arg"], json!({"x": 3}));
    // The action that ran, so a service can say which function made what without asking.
    assert_eq!(claims["aid"], task.action_id.to_string());
    assert!(claims["ach"].as_str().is_some_and(|hash| !hash.is_empty()));
    assert!(claims["anm"].as_str().is_some_and(|name| !name.is_empty()));
    assert_eq!(
        assign["assigner"], principal.user_sub,
        "a root's assigner is its caller"
    );
    assert_eq!(assign["org"], json!(principal.organization_identifier));
    assert_eq!(claims["org"], json!(principal.organization_identifier));

    let again = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 3, Some(&reference)),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert_eq!((again.task, again.created), (first.task, false));
    assert_eq!(
        queued(&ctx, executor).await.len(),
        1,
        "a resend is not dispatched"
    );
}

/// A delegated task names who assigned the tree, however deep: its `user` is whoever caused
/// this hop (the delegating agent), its `assigner` the root's caller, the token's `rcb`.
#[tokio::test]
async fn a_delegated_task_carries_the_roots_assigner() {
    let Some(ctx) = context().await else { return };
    let organization = format!("o-{}", uuid::Uuid::new_v4().simple());
    let human = agent(&ctx, Some(&organization)).await;
    let delegate = agent(&ctx, Some(&organization)).await;
    let executor = agent(&ctx, Some(&organization)).await;
    let (_, implementation) = action(&ctx, executor).await;
    let root_caller = principal(&ctx, human).await;
    let delegating = principal(&ctx, delegate).await;

    // In auto-mode, so the children are sent at once rather than held for approval.
    let root = backend::assign_with_status(
        &ctx,
        &root_caller,
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(implementation, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let child = backend::assign_with_status(
        &ctx,
        &delegating,
        &AssignInput {
            parent: Some(root.to_string()),
            ..echo(implementation, 2, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let grandchild = backend::assign_with_status(
        &ctx,
        &delegating,
        &AssignInput {
            parent: Some(child.to_string()),
            ..echo(implementation, 3, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;

    let frames = queued(&ctx, executor).await;
    for task in [child, grandchild] {
        let assign = frames
            .iter()
            .find(|frame| frame["task"] == task.to_string().as_str())
            .expect("the task was dispatched");
        assert_eq!(assign["user"], delegating.user_sub);
        assert_eq!(assign["assigner"], root_caller.user_sub);
        assert_eq!(assign["org"], json!(format!("assign-tests#{organization}")));
    }
}

/// An empty reference is no reference: a client that always sends the field must get a new
/// task per assign, not its first one back.
#[tokio::test]
async fn an_empty_reference_is_not_a_reference() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;

    let mut tasks = vec![];
    for x in [1, 2] {
        let assigned = backend::assign_with_status(
            &ctx,
            &principal,
            &echo(implementation, x, Some("")),
            AssignOrigin::default(),
        )
        .await
        .unwrap();
        assert!(assigned.created);
        assert!(!assigned.reference.is_empty());
        tasks.push(assigned.task);
    }
    assert_ne!(tasks[0], tasks[1]);
}

/// A reference found again is the same assign only when it asks for the same action with the
/// same arguments. Reused for anything else it is refused, not answered with the old task.
#[tokio::test]
async fn a_reference_names_one_action_with_one_set_of_arguments() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let reference = uuid::Uuid::new_v4().to_string();

    let first = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 1, Some(&reference)),
        AssignOrigin::default(),
    )
    .await
    .unwrap();

    // The very same assign, sent again: the task it already made.
    let again = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 1, Some(&reference)),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert_eq!((again.task, again.created), (first.task, false));

    // Other arguments under the same reference.
    let refused = refusal(&ctx, &principal, &echo(implementation, 2, Some(&reference))).await;
    assert_eq!(
        refused,
        format!(
            "Reference '{reference}' already names task {}, which was assigned with other arguments. A reference names one assignment: use a new one for a new call.",
            first.task
        )
    );

    // Another implementation under the same reference.
    let other_agent = agent(&ctx, None).await;
    let (_, other) = action(&ctx, other_agent).await;
    let refused = refusal(&ctx, &principal, &echo(other, 1, Some(&reference))).await;
    assert!(
        refused.contains("which was assigned to something else"),
        "{refused}"
    );

    // Nothing was created for either.
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM facade_task WHERE reference = $1")
        .bind(&reference)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(tasks, 1);
}

#[tokio::test]
async fn a_concurrent_duplicate_has_one_winner() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let reference = uuid::Uuid::new_v4().to_string();

    let racers = (0..8).map(|_| {
        let (ctx, principal, reference) = (ctx.clone(), principal.clone(), reference.clone());
        tokio::spawn(async move {
            backend::assign_with_status(
                &ctx,
                &principal,
                &echo(implementation, 1, Some(&reference)),
                AssignOrigin::default(),
            )
            .await
            .unwrap()
        })
    });
    let assigned: Vec<_> = futures::future::join_all(racers)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        assigned.iter().filter(|a| a.created).count(),
        1,
        "{assigned:?}"
    );
    assert!(assigned.iter().all(|a| a.task == assigned[0].task));
    assert_eq!(
        queued(&ctx, executor).await.len(),
        1,
        "the losers do not dispatch"
    );
}

#[tokio::test]
async fn children_dedupe_by_step_and_key_and_a_changed_call_is_refused() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let parent = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;

    let child = |reference: &str, step: Option<i64>, key: Option<&str>| AssignInput {
        parent: Some(parent.to_string()),
        parent_step: step,
        call_key: key.map(str::to_owned),
        ..echo(implementation, 2, Some(reference))
    };
    let stepped = backend::assign_with_status(
        &ctx,
        &principal,
        &child("a", Some(3), None),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert!(stepped.created);
    let task = row(&ctx, stepped.task).await;
    assert_eq!((task.root_id, task.parent_step), (Some(parent), Some(3)));
    // Re-issued after a restart: a fresh reference, the same step.
    let again = backend::assign_with_status(
        &ctx,
        &principal,
        &child("b", Some(3), None),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert_eq!((again.task, again.created), (stepped.task, false));

    let keyed = backend::assign_with_status(
        &ctx,
        &principal,
        &child("c", None, Some("k")),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert!(keyed.created);
    let elsewhere = AssignInput {
        action_hash: Some("another-action".into()),
        ..child("d", None, Some("k"))
    };
    let refused =
        backend::assign_with_status(&ctx, &principal, &elsewhere, AssignOrigin::default())
            .await
            .unwrap_err();
    assert!(
        refused
            .to_string()
            .starts_with("Nondeterministic workflow: call 'k' of task"),
        "{refused}"
    );
}

#[tokio::test]
async fn args_are_validated_and_roots_come_only_from_humans() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;

    let unknown = AssignInput {
        args: json!({"x": 1, "y": 2}).as_object().unwrap().clone(),
        ..echo(implementation, 1, None)
    };
    assert_eq!(
        backend::assign_with_status(&ctx, &principal, &unknown, AssignOrigin::default())
            .await
            .unwrap_err()
            .to_string(),
        "Unknown arguments ['y']; this action accepts ['x']"
    );

    // Over the socket, a parentless assign is refused, and answered rather than fatal.
    let reply = route(
        &ctx,
        executor,
        &frame(json!({"type": "ASSIGN_REQUEST", "reference": "r", "implementation": implementation.to_string(), "args": {"x": 1}})),
        None,
    )
    .await
    .unwrap();
    let Some(ToAgent::AssignResponse {
        task: None,
        created: false,
        error: Some(error),
        reference,
        ..
    }) = reply
    else {
        panic!("{reply:?}")
    };
    assert_eq!(reference, "r");
    assert!(
        error.starts_with("An agent may only assign dependent work"),
        "{error}"
    );
}

/// A dependency of `implementation` nobody auto-resolves.
async fn dependency(
    ctx: &Context,
    implementation: i64,
    key: &str,
    optional: bool,
    min: Option<i32>,
) {
    sqlx::query(
        "INSERT INTO facade_dependency (key, action_demands, state_demands, auto_resolvable, optional,
                                        min_viable_instances, implementation_id)
         VALUES ($2, '[]', '[]', false, $3, $4, $1)",
    )
    .bind(implementation)
    .bind(key)
    .bind(optional)
    .bind(min)
    .execute(&ctx.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_optional_dependency_may_stay_unbound() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let principal = principal(&ctx, executor).await;

    // Required and unmapped: refused.
    let (_, required) = action(&ctx, executor).await;
    dependency(&ctx, required, "camera", false, None).await;
    let refused = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(required, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        refused.starts_with("Dependency camera does not resolve itself"),
        "{refused}"
    );

    // Optional and unmapped: the task runs with the dependency unbound, whatever its minimum.
    let executor = agent(&ctx, None).await;
    let principal = self::principal(&ctx, executor).await;
    let (_, optional) = action(&ctx, executor).await;
    dependency(&ctx, optional, "stage", true, Some(2)).await;
    let assigned = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(optional, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    let snapshot: Value = sqlx::query_scalar("SELECT dependencies FROM facade_task WHERE id = $1")
        .bind(assigned.task)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(snapshot, json!({"stage": []}));

    // Optional but bound: the minimum still holds.
    let bound = AssignInput {
        dependencies: Some(vec![backend::ResolvedDependencyInput {
            key: "stage".into(),
            auto_resolve: false,
            mapped_agents: vec![backend::MappedAgentInput {
                key: "stage".into(),
                agent: executor.to_string(),
                dependencies: vec![],
                ..Default::default()
            }],
        }]),
        ..echo(optional, 2, None)
    };
    let refused = backend::assign_with_status(&ctx, &principal, &bound, AssignOrigin::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.starts_with("Not enough agents found for dependency stage"),
        "{refused}"
    );
}

/// A dependency of `implementation` on the `echo` action of `target`'s app.
async fn depends_on(
    ctx: &Context,
    implementation: i64,
    key: &str,
    target: i64,
    auto_resolvable: bool,
    optional: bool,
) {
    sqlx::query(
        "INSERT INTO facade_dependency (key, action_demands, state_demands, auto_resolvable, optional,
                                        app_filter, implementation_id)
         SELECT $2, '[{\"key\": \"echo\"}]', '[]', $4, $5, app.identifier, $1
           FROM facade_agent a JOIN authentikate_app app ON app.id = a.app_id WHERE a.id = $3",
    )
    .bind(implementation)
    .bind(key)
    .bind(target)
    .bind(auto_resolvable)
    .bind(optional)
    .execute(&ctx.db)
    .await
    .unwrap();
}

async fn snapshot(ctx: &Context, task: i64) -> Value {
    sqlx::query_scalar("SELECT dependencies FROM facade_task WHERE id = $1")
        .bind(task)
        .fetch_one(&ctx.db)
        .await
        .unwrap()
}

/// What a dependency binds: `agent` with its `echo`, and `below` under that.
fn bound(agent: i64, implementation: i64, below: Value) -> Value {
    json!([{"agent": agent.to_string(),
            "actions": {"echo": {"implementation": implementation.to_string(), "dependencies": below}}}])
}

fn pin(
    key: &str,
    agent: i64,
    below: Vec<backend::ResolvedDependencyInput>,
) -> backend::ResolvedDependencyInput {
    backend::ResolvedDependencyInput {
        key: key.into(),
        auto_resolve: false,
        mapped_agents: vec![backend::MappedAgentInput {
            key: key.into(),
            agent: agent.to_string(),
            dependencies: below,
            ..Default::default()
        }],
    }
}

/// Three agents of one organization, each with an `echo`: `(agent, implementation)`.
async fn chain(ctx: &Context) -> [(i64, i64); 3] {
    let organization = format!("o-{}", uuid::Uuid::new_v4().simple());
    let mut links = [(0, 0); 3];
    for link in &mut links {
        let agent = agent(ctx, Some(&organization)).await;
        *link = (agent, action(ctx, agent).await.1);
    }
    links
}

async fn refusal(ctx: &Context, principal: &CallerContext, input: &AssignInput) -> String {
    backend::assign_with_status(ctx, principal, input, AssignOrigin::default())
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test]
async fn the_tree_is_resolved_at_the_root_and_children_inherit_their_subtree() {
    let Some(ctx) = context().await else { return };
    let [(workflow_agent, workflow), (relay_agent, relay), (leaf_agent, leaf)] = chain(&ctx).await;
    depends_on(&ctx, workflow, "relay", relay_agent, true, false).await;
    depends_on(&ctx, relay, "leaf", leaf_agent, true, false).await;
    let principal = principal(&ctx, workflow_agent).await;

    let root = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(workflow, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let below = json!({"leaf": bound(leaf_agent, leaf, json!({}))});
    assert_eq!(
        snapshot(&ctx, root).await,
        json!({"relay": bound(relay_agent, relay, below.clone())})
    );

    // The workflow calls its dependency: the child lands on the relay and carries its subtree.
    let call = |parent: i64, dependency: &str| AssignInput {
        dependency: Some(dependency.into()),
        method: Some("echo".into()),
        parent: Some(parent.to_string()),
        args: json!({"x": 1}).as_object().unwrap().clone(),
        ..AssignInput::default()
    };
    let child = backend::assign_with_status(
        &ctx,
        &principal,
        &call(root, "relay"),
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    assert_eq!(snapshot(&ctx, child).await, below);
    let on: (i64, i64) =
        sqlx::query_as("SELECT agent_id, implementation_id FROM facade_task WHERE id = $1")
            .bind(child)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(on, (relay_agent, relay));

    // A guard one level down reads the child's subtree: the relay guards its leaf's state.
    let session = format!("s-{}", uuid::Uuid::new_v4());
    sqlx::query("UPDATE facade_agent SET active_session_id = $2 WHERE id = $1")
        .bind(leaf_agent)
        .bind(&session)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "WITH d AS (INSERT INTO facade_statedefinition (name, hash, ports, description, organization_id)
                    SELECT 'plate', $2, '[]', '', organization_id FROM facade_agent WHERE id = $1 RETURNING id)
         INSERT INTO facade_state (interface, key, created_at, updated_at, agent_id, definition_id)
         SELECT 'plate', 'plate', now(), now(), $1, d.id FROM d",
    )
    .bind(leaf_agent)
    .bind(uuid::Uuid::new_v4().to_string())
    .execute(&ctx.db)
    .await
    .unwrap();
    let guard = frame(
        json!({"type": "STATE_REVISION_REQUEST", "parent": child.to_string(),
                             "dependency": "leaf", "state": "plate", "since": null, "paths": []}),
    );
    assert!(matches!(
        route(&ctx, relay_agent, &guard, None).await.unwrap(),
        Some(ToAgent::StateRevisionResponse {
            revision: Some(_),
            error: None,
            ..
        })
    ));

    // The relay calls its own dependency from the subtree it inherited.
    let grandchild = backend::assign_with_status(
        &ctx,
        &principal,
        &call(child, "leaf"),
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    assert_eq!(snapshot(&ctx, grandchild).await, json!({}));
    assert_eq!(row(&ctx, grandchild).await.root_id, Some(root));
    // The root's own dependencies are not the child's.
    let refused = refusal(&ctx, &principal, &call(child, "relay")).await;
    assert_eq!(
        refused,
        "Dependency relay not found in parent task dependencies. It has [\"leaf\"]"
    );
}

#[tokio::test]
async fn an_object_in_memory_is_given_to_the_agent_that_holds_it_only() {
    let Some(ctx) = context().await else { return };
    let [(workflow_agent, workflow), (relay_agent, _), (leaf_agent, leaf)] = chain(&ctx).await;
    depends_on(&ctx, workflow, "relay", relay_agent, true, false).await;
    let principal = principal(&ctx, workflow_agent).await;
    let assigned = echo(workflow, 1, None);
    let root = backend::assign_with_status(&ctx, &principal, &assigned, AssignOrigin::default())
        .await
        .unwrap()
        .task;

    let mut held = vec![];
    for agent in [relay_agent, leaf_agent] {
        let object = uuid::Uuid::new_v4().simple().to_string();
        let by = facade::registration::ShelvedBy::Agent { task: None };
        facade::registration::shelve(&ctx.db, agent, "@test/frame", &object, None, None, by)
            .await
            .unwrap();
        held.push(json!({"__identifier": "@test/frame", "object": object}));
    }
    let given = |x: Value| json!({"x": x}).as_object().unwrap().clone();

    let call = AssignInput {
        dependency: Some("relay".into()),
        method: Some("echo".into()),
        parent: Some(root.to_string()),
        args: given(held[1].clone()),
        ..AssignInput::default()
    };
    let refused = refusal(&ctx, &principal, &call).await;
    assert!(refused.contains("relay is not bound to it"), "{refused}");

    let action: i64 =
        sqlx::query_scalar("SELECT action_id FROM facade_implementation WHERE id = $1")
            .bind(leaf)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    let elsewhere = AssignInput {
        action: Some(action.to_string()),
        args: given(json!({"deep": [held[0]]})),
        ..AssignInput::default()
    };
    let refused = refusal(&ctx, &principal, &elsewhere).await;
    assert!(
        refused.contains("holds the object in its memory"),
        "{refused}"
    );
    let both = AssignInput {
        args: given(json!(held)),
        ..elsewhere
    };
    let refused = refusal(&ctx, &principal, &both).await;
    assert!(refused.contains("different agents"), "{refused}");
}

#[tokio::test]
async fn a_pin_applies_at_its_own_level_only() {
    let Some(ctx) = context().await else { return };
    let [(workflow_agent, workflow), (relay_agent, relay), (leaf_agent, leaf)] = chain(&ctx).await;
    // The same key at both levels, and neither resolves by itself.
    depends_on(&ctx, workflow, "peer", relay_agent, false, false).await;
    depends_on(&ctx, relay, "peer", leaf_agent, false, false).await;
    let principal = principal(&ctx, workflow_agent).await;

    // The root's pin is not the relay's: its `peer` is still unpinned.
    let shallow = AssignInput {
        dependencies: Some(vec![pin("peer", relay_agent, vec![])]),
        ..echo(workflow, 1, None)
    };
    let refused = refusal(&ctx, &principal, &shallow).await;
    assert!(
        refused.starts_with("Dependency peer does not resolve itself"),
        "{refused}"
    );

    let nested = AssignInput {
        dependencies: Some(vec![pin(
            "peer",
            relay_agent,
            vec![pin("peer", leaf_agent, vec![])],
        )]),
        ..echo(workflow, 2, None)
    };
    let root = backend::assign_with_status(&ctx, &principal, &nested, AssignOrigin::default())
        .await
        .unwrap()
        .task;
    assert_eq!(
        snapshot(&ctx, root).await,
        json!({"peer": bound(relay_agent, relay,
                 json!({"peer": bound(leaf_agent, leaf, json!({}))}))})
    );
}

#[tokio::test]
async fn a_cycle_and_a_tree_too_deep_are_refused() {
    let Some(ctx) = context().await else { return };
    let [(workflow_agent, workflow), (relay_agent, relay), (leaf_agent, leaf)] = chain(&ctx).await;
    depends_on(&ctx, workflow, "relay", relay_agent, true, false).await;
    depends_on(&ctx, relay, "leaf", leaf_agent, true, false).await;
    let principal = principal(&ctx, workflow_agent).await;

    let shallow = Context {
        settings: Arc::new(Settings {
            dependency_max_depth: 0,
            ..(*ctx.settings).clone()
        }),
        ..ctx.clone()
    };
    assert_eq!(
        refusal(&shallow, &principal, &echo(workflow, 1, None)).await,
        format!("Dependencies nest deeper than 0 levels ({workflow} → {relay})")
    );

    depends_on(&ctx, leaf, "back", workflow_agent, true, false).await;
    assert_eq!(
        refusal(&ctx, &principal, &echo(workflow, 2, None)).await,
        format!(
            "Dependency cycle: implementation {workflow} depends on itself ({workflow} → {relay} → {leaf} → {workflow})"
        )
    );
}

#[tokio::test]
async fn an_unmet_dependency_below_refuses_the_root_and_a_dry_run_reports_it() {
    let Some(ctx) = context().await else { return };
    let [(workflow_agent, workflow), (relay_agent, relay), (leaf_agent, leaf)] = chain(&ctx).await;
    depends_on(&ctx, workflow, "relay", relay_agent, true, false).await;
    depends_on(&ctx, relay, "leaf", leaf_agent, false, false).await;
    let principal = principal(&ctx, workflow_agent).await;

    let reason = refusal(&ctx, &principal, &echo(workflow, 1, None)).await;
    assert!(
        reason.starts_with("Dependency leaf does not resolve itself"),
        "{reason}"
    );

    // The dry run names the node and goes on instead of refusing.
    let tree = backend::resolve_dependencies(&ctx, &principal, &workflow.to_string(), &[])
        .await
        .unwrap();
    assert_eq!(tree["satisfied"], json!(false));
    assert_eq!(tree["meta"]["relay"]["unmet"], Value::Null);
    let below = &tree["dependencies"]["relay"][0]["actions"]["echo"];
    assert_eq!(below["implementation"], json!(relay.to_string()));
    assert_eq!(below["dependencies"], json!({"leaf": []}));
    assert_eq!(below["meta"]["leaf"]["unmet"], json!(reason));
    let declared: i64 = sqlx::query_scalar(
        "SELECT id FROM facade_dependency WHERE implementation_id = $1 AND key = 'leaf'",
    )
    .bind(relay)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(
        below["meta"]["leaf"]["dependency"],
        json!(declared.to_string())
    );

    // Pinned one level down, the same dry run is satisfied, and is what an assign freezes.
    let pins = vec![pin(
        "relay",
        relay_agent,
        vec![pin("leaf", leaf_agent, vec![])],
    )];
    let tree = backend::resolve_dependencies(&ctx, &principal, &workflow.to_string(), &pins)
        .await
        .unwrap();
    assert_eq!(tree["satisfied"], json!(true));
    let frozen = json!({"relay": bound(relay_agent, relay,
                          json!({"leaf": bound(leaf_agent, leaf, json!({}))}))});
    let mut resolved = tree["dependencies"].clone();
    resolved["relay"][0]["actions"]["echo"]
        .as_object_mut()
        .unwrap()
        .remove("meta");
    assert_eq!(resolved, frozen);
    let pinned = AssignInput {
        dependencies: Some(pins),
        ..echo(workflow, 2, None)
    };
    let root = backend::assign_with_status(&ctx, &principal, &pinned, AssignOrigin::default())
        .await
        .unwrap()
        .task;
    assert_eq!(snapshot(&ctx, root).await, frozen);

    // An agent of another organization cannot be pinned: it binds nothing, and the dry run
    // says why; an assign pinned to it is refused, never run on whatever is left.
    let foreign = agent(&ctx, None).await;
    action(&ctx, foreign).await;
    let tree = backend::resolve_dependencies(
        &ctx,
        &principal,
        &workflow.to_string(),
        &[pin("relay", foreign, vec![])],
    )
    .await
    .unwrap();
    assert_eq!(tree["dependencies"]["relay"], json!([]));
    assert_eq!(tree["satisfied"], json!(false));
    let gone = AssignInput {
        dependencies: Some(vec![pin("relay", foreign, vec![])]),
        ..echo(workflow, 2, None)
    };
    match backend::assign_with_status(&ctx, &principal, &gone, AssignOrigin::default()).await {
        Err(BackendError::Refused(reason)) => {
            assert!(
                reason.contains("Dependency relay is pinned to agent"),
                "{reason}"
            )
        }
        other => panic!(
            "a pin to an agent that cannot take work is refused, got {:?}",
            other.map(|a| a.task)
        ),
    }

    // Another organization's implementation is not theirs to look into.
    let stranger = agent(&ctx, None).await;
    assert!(matches!(
        backend::resolve_dependencies(
            &ctx,
            &self::principal(&ctx, stranger).await,
            &workflow.to_string(),
            &[]
        )
        .await,
        Err(BackendError::Forbidden(_))
    ));
}

#[tokio::test]
async fn an_optional_dependency_below_stays_unbound() {
    let Some(ctx) = context().await else { return };
    let [(workflow_agent, workflow), (relay_agent, relay), (leaf_agent, _)] = chain(&ctx).await;
    depends_on(&ctx, workflow, "relay", relay_agent, true, false).await;
    depends_on(&ctx, relay, "leaf", leaf_agent, false, true).await;
    let principal = principal(&ctx, workflow_agent).await;
    let root = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(workflow, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    assert_eq!(
        snapshot(&ctx, root).await,
        json!({"relay": bound(relay_agent, relay, json!({"leaf": []}))})
    );
}

/// What a flow declares of a step: the action by its hash, under a slot of another name, and no
/// app. It binds to whoever implements it; a stateful one binds only when that is one agent.
#[tokio::test]
async fn a_dependency_by_hash_binds_its_implementer_and_a_stateful_one_only_one() {
    let Some(ctx) = context().await else { return };
    let organization = format!("o-{}", uuid::Uuid::new_v4().simple());
    let runner = agent(&ctx, Some(&organization)).await;
    let (_, flow) = action(&ctx, runner).await;
    let stage = agent(&ctx, Some(&organization)).await;
    let step = fitting_action(&ctx, &[(stage, None)]).await;
    let (hash, on_stage): (String, i64) = sqlx::query_as(
        "SELECT ac.hash, i.id FROM facade_action ac JOIN facade_implementation i ON i.action_id = ac.id
          WHERE ac.id = $1",
    )
    .bind(step)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO facade_dependency (key, action_demands, state_demands, auto_resolvable, optional, implementation_id)
         VALUES ('step', $2, '[]', true, false, $1)",
    )
    .bind(flow)
    .bind(json!([{"key": "move", "demand": {"hash": hash}}]))
    .execute(&ctx.db)
    .await
    .unwrap();
    let principal = principal(&ctx, runner).await;
    let binds = |agent: i64, implementation: i64| {
        json!({"step": [{"agent": agent.to_string(),
                         "actions": {"move": {"implementation": implementation.to_string(), "dependencies": {}}}}]})
    };

    let assigned = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(flow, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert_eq!(snapshot(&ctx, assigned.task).await, binds(stage, on_stage));

    // A second agent with the same step, now stateful: nobody said which one.
    let other = agent(&ctx, Some(&organization)).await;
    let on_other: i64 = sqlx::query_scalar(
        "INSERT INTO facade_implementation (interface, higher_order_config, created_at,
                                            updated_at, diagnostics, needs_token, provenance_audience,
                                            effects, execution, action_id, agent_id,
                                            dynamic_asks, dynamic_calls, dynamic_informs)
         VALUES ('echo', '{}', now(), now(), '[]', true, '[]', 'UNKNOWN', 'PLAIN',
                 $2, $1, true, true, true)
         RETURNING id",
    )
    .bind(other)
    .bind(step)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    sqlx::query("UPDATE facade_action SET stateful = true WHERE id = $1")
        .bind(step)
        .execute(&ctx.db)
        .await
        .unwrap();
    let refused = refusal(&ctx, &principal, &echo(flow, 2, None)).await;
    assert!(
        refused.starts_with("A stateful action is bound to one agent")
            && refused.contains("2 agents"),
        "{refused}"
    );
    let mut pinned = echo(flow, 3, None);
    pinned.dependencies = Some(vec![pin("step", other, vec![])]);
    let assigned = backend::assign_with_status(&ctx, &principal, &pinned, AssignOrigin::default())
        .await
        .unwrap();
    assert_eq!(snapshot(&ctx, assigned.task).await, binds(other, on_other));
}

/// Of the agents found for a dependency, one that lacks the action (an older version) is passed
/// over, and each call goes to the least busy of the others. With nobody there, nothing starts.
#[tokio::test]
async fn a_dependency_passes_over_who_cannot_and_calls_the_least_busy() {
    let Some(ctx) = context().await else { return };
    let [(runner, workflow), (one, on_one), (two, on_two)] = chain(&ctx).await;
    let organization: String = sqlx::query_scalar(
        "SELECT o.identifier FROM authentikate_organization o JOIN facade_agent a ON a.organization_id = o.id
          WHERE a.id = $1",
    )
    .bind(runner)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    let old = agent(&ctx, Some(&organization)).await;
    // All three are one app, and `old` has no `echo`.
    sqlx::query(
        "UPDATE facade_agent SET app_id = (SELECT app_id FROM facade_agent WHERE id = $1)
          WHERE id = ANY($2)",
    )
    .bind(one)
    .bind(vec![two, old])
    .execute(&ctx.db)
    .await
    .unwrap();
    depends_on(&ctx, workflow, "peer", one, true, false).await;
    let principal = principal(&ctx, runner).await;

    let root = backend::assign_with_status(
        &ctx,
        &principal,
        // Under ASK the calls would wait for a decision, and what waits is no load.
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(workflow, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let mut both = bound(one, on_one, json!({}));
    let second = bound(two, on_two, json!({}));
    both.as_array_mut().unwrap().push(second[0].clone());
    assert_eq!(snapshot(&ctx, root).await, json!({"peer": both}));

    // Each call stays open, so four of them end up two and two.
    for x in 0..4 {
        let call = AssignInput {
            dependency: Some("peer".into()),
            method: Some("echo".into()),
            parent: Some(root.to_string()),
            args: json!({"x": x}).as_object().unwrap().clone(),
            ..AssignInput::default()
        };
        backend::assign_with_status(&ctx, &principal, &call, AssignOrigin::default())
            .await
            .unwrap();
    }
    let calls: Vec<i64> = sqlx::query_scalar(
        "SELECT count(*) FROM facade_task WHERE parent_id = $1 GROUP BY agent_id",
    )
    .bind(root)
    .fetch_all(&ctx.db)
    .await
    .unwrap();
    assert_eq!(calls, [2, 2]);

    // `two` is done with its calls: the next ones are all its, unless they go round.
    sqlx::query("UPDATE facade_task SET is_done = true WHERE parent_id = $1 AND agent_id = $2")
        .bind(root)
        .bind(two)
        .execute(&ctx.db)
        .await
        .unwrap();
    for (x, balance, expected) in [
        (10, "ROUND_ROBIN", vec![one, two]),
        (20, "LEAST_BUSY", vec![two, two]),
    ] {
        let mut went = vec![];
        for x in [x, x + 1] {
            let call = AssignInput {
                dependency: Some("peer".into()),
                method: Some("echo".into()),
                parent: Some(root.to_string()),
                balance: Some(balance.into()),
                args: json!({"x": x}).as_object().unwrap().clone(),
                ..AssignInput::default()
            };
            let task =
                backend::assign_with_status(&ctx, &principal, &call, AssignOrigin::default())
                    .await
                    .unwrap()
                    .task;
            let agent: i64 = sqlx::query_scalar("SELECT agent_id FROM facade_task WHERE id = $1")
                .bind(task)
                .fetch_one(&ctx.db)
                .await
                .unwrap();
            went.push(agent);
        }
        went.sort();
        assert_eq!(went, expected, "{balance}");
    }
    let unknown = AssignInput {
        balance: Some("FASTEST".into()),
        ..echo(workflow, 3, None)
    };
    let refused = refusal(&ctx, &principal, &unknown).await;
    assert!(refused.starts_with("balance is LEAST_BUSY"), "{refused}");

    sqlx::query("UPDATE facade_agent SET connected = false WHERE id = ANY($1)")
        .bind(vec![one, two, old])
        .execute(&ctx.db)
        .await
        .unwrap();
    let refused = refusal(&ctx, &principal, &echo(workflow, 2, None)).await;
    assert!(
        refused.starts_with("Not enough agents found for dependency peer: it needs at least 1"),
        "{refused}"
    );
}

#[tokio::test]
async fn an_auto_resolvable_dependency_without_an_app_is_unbound() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let declare = |key: &'static str, optional: bool| {
        sqlx::query(
            "INSERT INTO facade_dependency (key, action_demands, state_demands, auto_resolvable, optional, implementation_id)
             VALUES ($2, '[]', '[]', true, $3, $1)",
        )
        .bind(implementation)
        .bind(key)
        .bind(optional)
        .execute(&ctx.db)
    };
    declare("maybe", true).await.unwrap();
    let assigned = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert_eq!(snapshot(&ctx, assigned.task).await, json!({"maybe": []}));

    declare("needed", false).await.unwrap();
    let refused = refusal(&ctx, &principal, &echo(implementation, 2, None)).await;
    assert!(
        refused.starts_with("Dependency needed is auto resolvable but names no app"),
        "{refused}"
    );
}

#[tokio::test]
async fn an_assign_request_answers_and_a_resend_is_not_created_again() {
    let Some(ctx) = context().await else { return };
    let caller = agent(&ctx, None).await;
    let executor = agent(&ctx, None).await;
    let (_, parent_implementation) = action(&ctx, caller).await;
    // Addressed by agent + interface, the executor's implementation of `echo`.
    action(&ctx, executor).await;
    // An unattended run (AUTO): its children are handed on without anyone approving them.
    let parent = backend::assign_with_status(
        &ctx,
        &principal(&ctx, caller).await,
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(parent_implementation, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;

    let request = json!({
        "type": "ASSIGN_REQUEST", "reference": "child-1", "parent": parent.to_string(),
        "agent": executor.to_string(), "interface": "echo", "args": {"x": 5},
    });
    let reply = route(&ctx, caller, &frame(request.clone()), None)
        .await
        .unwrap();
    let Some(ToAgent::AssignResponse {
        task: Some(task),
        created: true,
        error: None,
        ..
    }) = reply
    else {
        panic!("{reply:?}")
    };
    let frames = queued(&ctx, executor).await;
    assert_eq!(frames.last().unwrap()["task"], task);
    assert_eq!(frames.last().unwrap()["parent"], parent.to_string());

    // The executor reports; the caller, restarted, asks for the same child again.
    for kind in ["STARTED", "COMPLETED"] {
        route(
            &ctx,
            executor,
            &frame(json!({"type": kind, "task": task})),
            None,
        )
        .await
        .unwrap();
    }
    let reply = route(&ctx, caller, &frame(request), None).await.unwrap();
    assert!(
        matches!(&reply, Some(ToAgent::AssignResponse { task: Some(t), created: false, .. }) if *t == task),
        "{reply:?}"
    );
    // What follows the answer: the child's events so far, as the mirrors the live ones were.
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM facade_taskevent WHERE task_id = $1 ORDER BY id")
            .bind(task.parse::<i64>().unwrap())
            .fetch_all(&ctx.db)
            .await
            .unwrap();
    let replayed: Vec<Value> = child_mirrors(&ctx, &task)
        .await
        .unwrap()
        .iter()
        .map(|m| serde_json::to_value(m).unwrap())
        .collect();
    assert_eq!(
        replayed,
        vec![
            json!({"type": "STARTED_EVENT", "task": task, "event": ids[0].to_string()}),
            json!({"type": "COMPLETED_EVENT", "task": task, "event": ids[1].to_string()}),
        ]
    );
}

/// The child ended between two calls of a resumed workflow: its events were sent already, to a
/// process that waited for no task yet, and are not acknowledged. They follow the answer anyway.
#[tokio::test]
async fn a_child_found_again_is_told_whole_whatever_was_sent_before() {
    use facade::consumers::agent_queue;
    let Some(ctx) = context().await else { return };
    let caller = agent(&ctx, None).await;
    let executor = agent(&ctx, None).await;
    let (_, parent_implementation) = action(&ctx, caller).await;
    action(&ctx, executor).await;
    let parent = backend::assign_with_status(
        &ctx,
        &principal(&ctx, caller).await,
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(parent_implementation, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let request = json!({
        "type": "ASSIGN_REQUEST", "reference": "child-1", "parent": parent.to_string(),
        "agent": executor.to_string(), "interface": "echo", "args": {"x": 5},
    });
    let Some(ToAgent::AssignResponse {
        task: Some(task), ..
    }) = route(&ctx, caller, &frame(request.clone()), None)
        .await
        .unwrap()
    else {
        panic!()
    };
    agent_queue::resume(&ctx.db, caller, 0).await.unwrap();
    let report = async |body: Value| {
        route(&ctx, executor, &frame(body), None).await.unwrap();
    };
    report(json!({"type": "STARTED", "task": task})).await;
    report(json!({"type": "YIELD", "task": task, "returns": {"return0": 12}})).await;
    // Sent up to here, and not acknowledged; the end is still to be sent.
    agent_queue::number(&ctx.db, caller).await.unwrap();
    let sent = agent_queue::read(&ctx.db, caller, 0).await.unwrap();
    report(json!({"type": "COMPLETED", "task": task})).await;

    // The resumed workflow makes the call again, as an agent does: numbered.
    let mut again = request;
    again["pos"] = json!(1);
    again["journal_session"] = json!(format!("js-{}", uuid::Uuid::new_v4()));
    facade::message_router::route_socket(&ctx, caller, &frame(again), None)
        .await
        .expect("the request is answered");
    agent_queue::number(&ctx.db, caller).await.unwrap();
    let after = agent_queue::read(&ctx.db, caller, sent.last().unwrap().pos)
        .await
        .unwrap();
    let kinds: Vec<String> = after
        .into_iter()
        .filter_map(|stored| stored.frame)
        .map(|frame| {
            let frame: Value = serde_json::from_str(&frame).unwrap();
            frame["type"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "ASSIGN_RESPONSE",
            "STARTED_EVENT",
            "YIELD_EVENT",
            "COMPLETED_EVENT"
        ]
    );
}

#[tokio::test]
async fn only_the_caller_controls_and_the_deadlines_are_columns() {
    let Some(ctx) = context().await else { return };
    let organization = format!("o-{}", uuid::Uuid::new_v4().simple());
    let caller = agent(&ctx, Some(&organization)).await;
    let stranger = agent(&ctx, Some(&organization)).await;
    let executor = agent(&ctx, Some(&organization)).await;
    let (_, parent_implementation) = action(&ctx, caller).await;
    let (_, implementation) = action(&ctx, executor).await;
    // An unattended run (AUTO): its children are handed on without anyone approving them.
    let parent = backend::assign_with_status(
        &ctx,
        &principal(&ctx, caller).await,
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(parent_implementation, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let assign = |reference: &str| {
        frame(json!({
            "type": "ASSIGN_REQUEST", "reference": reference, "parent": parent.to_string(),
            "implementation": implementation.to_string(), "args": {"x": 1},
        }))
    };
    let Some(ToAgent::AssignResponse {
        task: Some(child), ..
    }) = route(&ctx, caller, &assign("c1"), None).await.unwrap()
    else {
        panic!()
    };

    // Not its caller.
    let reply = route(
        &ctx,
        stranger,
        &frame(json!({"type": "CANCEL_REQUEST", "task": child})),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        reply,
        Some(ToAgent::ControlResponse {
            request: match &reply {
                Some(ToAgent::ControlResponse { request, .. }) => request.clone(),
                _ => unreachable!(),
            },
            task: Some(child.clone()),
            accepted: false,
            error: Some("Not authorized to control this task (not its caller).".into()),
        })
    );

    // Its caller: CANCELLING, the instruct row, a deadline of auto_interrupt, the frame sent.
    let before = Utc::now();
    let reply = route(
        &ctx,
        caller,
        &frame(json!({"type": "CANCEL_REQUEST", "task": child, "auto_interrupt": 5.0})),
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(&reply, Some(ToAgent::ControlResponse { accepted: true, task: Some(t), .. }) if *t == child),
        "{reply:?}"
    );
    let child_id: i64 = child.parse().unwrap();
    let task = row(&ctx, child_id).await;
    assert_eq!(task.latest_instruct_kind, "CANCEL");
    let deadline = task.interrupt_at.unwrap() - before;
    assert!(
        deadline > chrono::Duration::seconds(4) && deadline < chrono::Duration::seconds(7),
        "{deadline}"
    );
    assert_eq!(
        events(&ctx, child_id).await,
        vec![("CANCELLING".into(), None)]
    );
    // ... and mirrored to the caller as CANCELLING_EVENT, `seq` the event's id: through the
    // caller's own queue, since it is the agent whose running task asked for the child.
    let event_id: i64 = sqlx::query_scalar("SELECT id FROM facade_taskevent WHERE task_id = $1")
        .bind(child_id)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    let mut mirror = queued(&ctx, caller)
        .await
        .into_iter()
        .find(|frame| frame["type"] == "CANCELLING_EVENT")
        .expect("the event waits in its caller's queue");
    mirror.as_object_mut().unwrap().remove("id");
    assert_eq!(
        mirror,
        json!({"type": "CANCELLING_EVENT", "task": child, "event": event_id.to_string()})
    );
    let caller_row: i64 = sqlx::query_scalar("SELECT caller_id FROM facade_task WHERE id = $1")
        .bind(child_id)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(
        instructs(&ctx, child_id).await,
        vec![("CANCEL".into(), Some(caller_row))]
    );
    let frames = queued(&ctx, executor).await;
    assert_eq!(frames.last().unwrap()["type"], "CANCEL");

    // A pause arms no deadline (it clears one).
    route(
        &ctx,
        caller,
        &frame(json!({"type": "PAUSE_REQUEST", "task": child})),
        None,
    )
    .await
    .unwrap();
    assert_eq!(row(&ctx, child_id).await.interrupt_at, None);

    // An interrupt of the root reaches the open descendants, with the global deadline.
    backend::request_control(&ctx, &parent.to_string(), Control::Interrupt, None)
        .await
        .unwrap();
    for task in [parent, child_id] {
        let row = row(&ctx, task).await;
        assert_eq!(row.latest_instruct_kind, "INTERRUPT");
        let deadline = row.interrupt_at.unwrap() - Utc::now();
        assert!(deadline > chrono::Duration::seconds(55), "{deadline}");
        assert_eq!(events(&ctx, task).await.last().unwrap().0, "INTERRUPTING");
    }

    sqlx::query("UPDATE facade_task SET is_done = true WHERE id = $1")
        .bind(child_id)
        .execute(&ctx.db)
        .await
        .unwrap();
    let reply = route(
        &ctx,
        caller,
        &frame(json!({"type": "RESUME_REQUEST", "task": child})),
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(&reply, Some(ToAgent::ControlResponse { accepted: false, error: Some(e), .. }) if e == "Task is already terminal"),
        "{reply:?}"
    );
}

#[tokio::test]
async fn a_delayed_task_waits_and_a_cancel_settles_it() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let delayed = AssignInput {
        not_before: Some(Utc::now() + chrono::Duration::hours(1)),
        ..echo(implementation, 1, None)
    };
    let assigned = backend::assign_with_status(&ctx, &principal, &delayed, AssignOrigin::default())
        .await
        .unwrap();
    let task = row(&ctx, assigned.task).await;
    assert_eq!((task.dispatched_at, task.dispatch_attempts), (None, 0));
    assert!(
        queued(&ctx, executor).await.is_empty(),
        "not handed over yet"
    );

    let with_hooks = AssignInput {
        hooks: Some(vec![backend::HookInput {
            kind: "INIT".into(),
            hash: "h".into(),
        }]),
        ..delayed
    };
    assert_eq!(
        backend::assign_with_status(&ctx, &principal, &with_hooks, AssignOrigin::default())
            .await
            .unwrap_err()
            .to_string(),
        "A delayed task (not_before in the future) cannot carry hooks"
    );

    backend::request_control(
        &ctx,
        &assigned.task.to_string(),
        backend::Control::Cancel,
        None,
    )
    .await
    .unwrap();
    let task = row(&ctx, assigned.task).await;
    assert_eq!(
        (
            task.latest_event_kind.as_str(),
            task.latest_instruct_kind.as_str(),
            task.is_done
        ),
        ("CANCELLED", "CANCEL", true)
    );
    assert_eq!(
        events(&ctx, assigned.task).await,
        vec![(
            "CANCELLED".into(),
            Some("Settled before it was due — never dispatched.".into())
        )]
    );
    assert_eq!(
        instructs(&ctx, assigned.task).await,
        vec![("CANCEL".into(), None)]
    );
    assert!(queued(&ctx, executor).await.is_empty(), "nothing is sent");
    assert!(matches!(
        backend::request_control(
            &ctx,
            &assigned.task.to_string(),
            backend::Control::Cancel,
            None
        )
        .await,
        Err(BackendError::Refused(_))
    ));
}

#[tokio::test]
async fn a_guard_sees_changes_but_not_its_own() {
    let Some(ctx) = context().await else { return };
    let workflow_agent = agent(&ctx, None).await;
    let owner = agent(&ctx, None).await;
    let (_, workflow) = action(&ctx, workflow_agent).await;
    let (_, dispense) = action(&ctx, owner).await;
    let session = format!("s-{}", uuid::Uuid::new_v4());
    sqlx::query("UPDATE facade_agent SET active_session_id = $2 WHERE id = $1")
        .bind(owner)
        .bind(&session)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "WITH d AS (INSERT INTO facade_statedefinition (name, hash, ports, description, organization_id)
                    SELECT 'plate', $2, '[]', '', organization_id FROM facade_agent WHERE id = $1 RETURNING id)
         INSERT INTO facade_state (interface, key, created_at, updated_at, agent_id, definition_id)
         SELECT 'plate', 'plate', now(), now(), $1, d.id FROM d",
    )
    .bind(owner)
    .bind(uuid::Uuid::new_v4().to_string())
    .execute(&ctx.db)
    .await
    .unwrap();

    let parent = backend::assign_with_status(
        &ctx,
        &principal(&ctx, workflow_agent).await,
        &echo(workflow, 1, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    sqlx::query("UPDATE facade_task SET dependencies = $2 WHERE id = $1")
        .bind(parent)
        .bind(json!({"robot": [{"agent": owner.to_string(), "actions": {}}]}))
        .execute(&ctx.db)
        .await
        .unwrap();
    let Some(ToAgent::AssignResponse { task: Some(own_call), .. }) = route(
        &ctx,
        workflow_agent,
        &frame(json!({"type": "ASSIGN_REQUEST", "parent": parent.to_string(), "implementation": dispense.to_string(), "args": {"x": 1}})),
        None,
    )
    .await
    .unwrap() else {
        panic!()
    };

    let guard = |since: Option<Value>, paths: Vec<&str>| {
        frame(
            json!({"type": "STATE_REVISION_REQUEST", "parent": parent.to_string(), "dependency": "robot",
                     "state": "plate", "since": since, "paths": paths}),
        )
    };
    let patch = |rev: u64, path: &str, task: Option<&str>| {
        frame(
            json!({"type": "STATE_PATCH", "session_id": session, "global_rev": rev, "state_name": "plate",
                     "ts": 1.0, "op": "replace", "path": path, "value": 1, "old_value": null, "task_id": task}),
        )
    };
    route(&ctx, owner, &patch(1, "/wells/a1", None), None)
        .await
        .unwrap();

    let Some(ToAgent::StateRevisionResponse {
        revision: Some(revision),
        changed: None,
        error: None,
        ..
    }) = route(&ctx, workflow_agent, &guard(None, vec![]), None)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(revision, json!({"session": session, "global_rev": 1}));

    // The workflow's own call changes the plate: not news.
    route(&ctx, owner, &patch(2, "/wells/a2", Some(&own_call)), None)
        .await
        .unwrap();
    let reply = route(
        &ctx,
        workflow_agent,
        &guard(Some(revision.clone()), vec![]),
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            &reply,
            Some(ToAgent::StateRevisionResponse {
                changed: Some(false),
                ..
            })
        ),
        "{reply:?}"
    );

    // Someone else's change, outside the watched paths, then inside.
    route(&ctx, owner, &patch(3, "/lid", None), None)
        .await
        .unwrap();
    let reply = route(
        &ctx,
        workflow_agent,
        &guard(Some(revision.clone()), vec!["wells"]),
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            &reply,
            Some(ToAgent::StateRevisionResponse {
                changed: Some(false),
                ..
            })
        ),
        "{reply:?}"
    );
    let reply = route(
        &ctx,
        workflow_agent,
        &guard(Some(revision.clone()), vec!["lid"]),
        None,
    )
    .await
    .unwrap();
    let Some(ToAgent::StateRevisionResponse {
        changed: Some(true),
        detail: Some(detail),
        ..
    }) = reply
    else {
        panic!("{reply:?}")
    };
    assert_eq!(
        detail,
        "'plate' changed at /lid (by the agent itself) since the workflow last saw it."
    );

    // Another session: set up again.
    let stale = json!({"session": "an-earlier-one", "global_rev": 1});
    let reply = route(&ctx, workflow_agent, &guard(Some(stale), vec![]), None)
        .await
        .unwrap();
    assert!(
        matches!(&reply, Some(ToAgent::StateRevisionResponse { detail: Some(d), .. }) if d == "'plate' was set up again: its agent restarted since."),
        "{reply:?}"
    );

    // Only the workflow's own agent asks.
    let reply = route(&ctx, owner, &guard(None, vec![]), None)
        .await
        .unwrap();
    assert!(
        matches!(&reply, Some(ToAgent::StateRevisionResponse { error: Some(e), .. }) if e == "A guard is asked by the agent running the workflow."),
        "{reply:?}"
    );
}

/// A space of `agent`'s organization (and user), named `name`.
async fn space(ctx: &Context, agent: i64, name: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO facade_space (name, creator_id, organization_id)
         SELECT $2, a.user_id, a.organization_id FROM facade_agent a WHERE a.id = $1 RETURNING id",
    )
    .bind(agent)
    .bind(name)
    .fetch_one(&ctx.db)
    .await
    .unwrap()
}

async fn space_of(ctx: &Context, task: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT space_id FROM facade_task WHERE id = $1")
        .bind(task)
        .fetch_one(&ctx.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_root_run_keeps_the_space_it_was_started_in() {
    let Some(ctx) = context().await else { return };
    let executor = agent(&ctx, None).await;
    let (_, implementation) = action(&ctx, executor).await;
    let principal = principal(&ctx, executor).await;
    let lab = space(&ctx, executor, "lab").await;

    let hinted = AssignInput {
        space: Some(lab.to_string()),
        ..echo(implementation, 1, None)
    };
    let assigned = backend::assign_with_status(&ctx, &principal, &hinted, AssignOrigin::default())
        .await
        .unwrap();
    assert_eq!(space_of(&ctx, assigned.task).await, Some(lab));

    let plain = backend::assign_with_status(
        &ctx,
        &principal,
        &echo(implementation, 2, None),
        AssignOrigin::default(),
    )
    .await
    .unwrap();
    assert_eq!(space_of(&ctx, plain.task).await, None);

    // Another organization's space is refused as if it did not exist.
    let stranger = agent(&ctx, None).await;
    let theirs = space(&ctx, stranger, "elsewhere").await;
    let foreign = AssignInput {
        space: Some(theirs.to_string()),
        ..echo(implementation, 3, None)
    };
    assert_eq!(
        backend::assign_with_status(&ctx, &principal, &foreign, AssignOrigin::default())
            .await
            .unwrap_err()
            .to_string(),
        format!("No Space {theirs} in this organization.")
    );
}

/// An agent calls an action it names directly (found at run time, not a declared dependency)
/// only from a task it runs itself, whose implementation declares `dynamic_calls`, with its
/// token granting `rekuest_dynamic_call`.
#[tokio::test]
async fn a_call_found_at_run_time_needs_its_own_task_the_flag_and_the_scope() {
    let Some(ctx) = context().await else { return };
    let caller = agent(&ctx, None).await;
    let executor = agent(&ctx, None).await;
    let (_, parent_implementation) = action(&ctx, caller).await;
    action(&ctx, executor).await;
    let parent = backend::assign_with_status(
        &ctx,
        &principal(&ctx, caller).await,
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(parent_implementation, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let request = |reference: &str| {
        frame(json!({
            "type": "ASSIGN_REQUEST", "reference": reference, "parent": parent.to_string(),
            "agent": executor.to_string(), "interface": "echo", "args": {"x": 5},
        }))
    };
    let refusal = |reply: Option<ToAgent>| match reply {
        Some(ToAgent::AssignResponse {
            error: Some(error),
            task: None,
            ..
        }) => error,
        other => panic!("not refused: {other:?}"),
    };

    sqlx::query("UPDATE facade_implementation SET dynamic_calls = false WHERE id = $1")
        .bind(parent_implementation)
        .execute(&ctx.db)
        .await
        .unwrap();
    let reply = route(&ctx, caller, &request("undeclared"), None)
        .await
        .unwrap();
    assert!(refusal(reply).contains("dynamic_calls"));

    sqlx::query("UPDATE facade_implementation SET dynamic_calls = true WHERE id = $1")
        .bind(parent_implementation)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query("UPDATE facade_agent SET granted_scopes = '[\"rekuest_read\"]' WHERE id = $1")
        .bind(caller)
        .execute(&ctx.db)
        .await
        .unwrap();
    let reply = route(&ctx, caller, &request("ungranted"), None)
        .await
        .unwrap();
    assert!(refusal(reply).contains("rekuest_dynamic_call"));

    // Another agent cannot borrow the flagged task as its parent.
    let reply = route(&ctx, executor, &request("borrowed"), None)
        .await
        .unwrap();
    assert!(refusal(reply).contains("not one of this agent's"));

    sqlx::query(
        "UPDATE facade_agent SET granted_scopes = '[\"rekuest_dynamic_call\"]' WHERE id = $1",
    )
    .bind(caller)
    .execute(&ctx.db)
    .await
    .unwrap();
    let reply = route(&ctx, caller, &request("granted"), None)
        .await
        .unwrap();
    assert!(
        matches!(
            reply,
            Some(ToAgent::AssignResponse {
                task: Some(_),
                error: None,
                ..
            })
        ),
        "{reply:?}"
    );
}

/// A call through a declared dependency needs the agent's token to grant
/// `rekuest_dependency_call`, comes only from a task the agent runs itself, and carries no hooks
/// that start more work unless the action declares `dynamic_calls`. (These refusals come before
/// the dependency is resolved, so none is set up.)
#[tokio::test]
async fn a_dependency_call_needs_its_own_task_and_the_scope_and_no_hooks() {
    let Some(ctx) = context().await else { return };
    let caller = agent(&ctx, None).await;
    let other = agent(&ctx, None).await;
    let (_, parent_implementation) = action(&ctx, caller).await;
    let parent = backend::assign_with_status(
        &ctx,
        &principal(&ctx, caller).await,
        &AssignInput {
            policy: Some("AUTO".into()),
            ..echo(parent_implementation, 1, None)
        },
        AssignOrigin::default(),
    )
    .await
    .unwrap()
    .task;
    let request = |reference: &str, hooks: Value| {
        frame(json!({
            "type": "ASSIGN_REQUEST", "reference": reference, "parent": parent.to_string(),
            "dependency": "leaf", "method": "echo", "args": {"x": 5}, "hooks": hooks,
        }))
    };
    let error = |reply: Option<ToAgent>| match reply {
        Some(ToAgent::AssignResponse { error, .. }) => error.unwrap_or_default(),
        other => panic!("no assign response: {other:?}"),
    };

    sqlx::query("UPDATE facade_agent SET granted_scopes = '[\"rekuest_read\"]' WHERE id = $1")
        .bind(caller)
        .execute(&ctx.db)
        .await
        .unwrap();
    let reply = route(&ctx, caller, &request("ungranted", json!(null)), None)
        .await
        .unwrap();
    assert!(error(reply).contains("rekuest_dependency_call"));

    let reply = route(&ctx, other, &request("borrowed", json!(null)), None)
        .await
        .unwrap();
    assert!(error(reply).contains("not one of this agent's"));

    sqlx::query(
        "UPDATE facade_agent SET granted_scopes = '[\"rekuest_dependency_call\"]' WHERE id = $1",
    )
    .bind(caller)
    .execute(&ctx.db)
    .await
    .unwrap();
    let reply = route(&ctx, caller, &request("granted", json!(null)), None)
        .await
        .unwrap();
    let granted = error(reply);
    assert!(
        !granted.contains("rekuest_dependency_call") && !granted.contains("dynamic_calls"),
        "{granted}"
    );

    sqlx::query("UPDATE facade_implementation SET dynamic_calls = false WHERE id = $1")
        .bind(parent_implementation)
        .execute(&ctx.db)
        .await
        .unwrap();
    let hooked = json!([{"kind": "INIT", "hash": "a".repeat(64)}]);
    let reply = route(&ctx, caller, &request("hooked", hooked), None)
        .await
        .unwrap();
    assert!(error(reply).contains("hooks that start more work"));
}

#[tokio::test]
async fn a_binding_names_the_agents_action_state_and_lock_the_implementation_calls_otherwise() {
    let Some(ctx) = context().await else { return };
    let organization = format!("o-{}", uuid::Uuid::new_v4().simple());
    let runner = agent(&ctx, Some(&organization)).await;
    let (_, flow) = action(&ctx, runner).await;
    // The stage calls it `transport`, `stage_position` and `axes`; the flow `carry`, `position`, `motion`.
    // The flow carries a `distance`, which is the `x` of `transport`.
    let stage = agent(&ctx, Some(&organization)).await;
    let (transport, on_stage) = action(&ctx, stage).await;
    sqlx::query("UPDATE facade_action SET key = 'transport' WHERE id = $1")
        .bind(transport)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "WITH d AS (
            INSERT INTO facade_statedefinition (name, hash, ports, description, organization_id)
            SELECT 'position', $2, '[]', '', organization_id FROM facade_agent WHERE id = $1 RETURNING id)
         INSERT INTO facade_state (interface, key, created_at, updated_at, agent_id, definition_id)
         SELECT 'stage_position', 'stage_position', now(), now(), $1, d.id FROM d",
    )
    .bind(stage)
    .bind(uuid::Uuid::new_v4().to_string())
    .execute(&ctx.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO facade_lock (agent_id, key) VALUES ($1, 'axes')")
        .bind(stage)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query("UPDATE facade_agent SET features = '[\"locks\"]' WHERE id = $1")
        .bind(stage)
        .execute(&ctx.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO facade_dependency (key, action_demands, state_demands, locks, auto_resolvable,
                                        optional, implementation_id)
         VALUES ('stage', '[{\"key\": \"carry\", \"demand\": {\"arg_matches\": [{\"at\": 0, \"key\": \"distance\", \"kind\": \"INT\"}]}}]', '[{\"key\": \"position\"}]', '[\"motion\"]',
                 false, false, $1)",
    )
    .bind(flow)
    .execute(&ctx.db)
    .await
    .unwrap();
    let principal = principal(&ctx, runner).await;
    let named = |name: &str, to: &str| (name.to_owned(), to.to_owned());
    let bind = |actions: Vec<(String, String)>| {
        let mut pinned = pin("stage", stage, vec![]);
        let mapped = &mut pinned.mapped_agents[0];
        mapped.actions = actions
            .into_iter()
            .map(|(name, action)| backend::ActionNameInput { name, action })
            .collect();
        mapped.states = vec![backend::StateNameInput {
            name: "position".into(),
            state: "stage_position".into(),
        }];
        mapped.locks = vec![backend::LockNameInput {
            name: "motion".into(),
            lock: "axes".into(),
        }];
        mapped.args = vec![backend::ArgNameInput {
            method: "carry".into(),
            name: "distance".into(),
            arg: "x".into(),
        }];
        pinned
    };

    // By the names alone, the stage has none of them.
    let mut plain = echo(flow, 1, None);
    plain.dependencies = Some(vec![pin("stage", stage, vec![])]);
    let refused = refusal(&ctx, &principal, &plain).await;
    assert!(
        refused.contains("stage_position") || refused.contains("position"),
        "{refused}"
    );

    // A name the flow never uses is a typo, not ignored.
    let mut typo = echo(flow, 2, None);
    typo.dependencies = Some(vec![bind(vec![named("cary", "transport")])]);
    let refused = refusal(&ctx, &principal, &typo).await;
    assert!(refused.contains("uses no action \"cary\""), "{refused}");

    let mut renamed = echo(flow, 3, None);
    renamed.dependencies = Some(vec![bind(vec![named("carry", "transport")])]);
    let assigned = backend::assign_with_status(&ctx, &principal, &renamed, AssignOrigin::default())
        .await
        .unwrap();
    assert_eq!(
        snapshot(&ctx, assigned.task).await,
        json!({"stage": [{"agent": stage.to_string(),
                          "actions": {"carry": {"implementation": on_stage.to_string(), "dependencies": {}}},
                          "names": {"actions": {"carry": "transport"},
                                    "states": {"position": "stage_position"},
                                    "locks": {"motion": "axes"},
                                    "args": {"carry": {"distance": "x"}}}}]})
    );

    // The call goes over with the stage's own argument, and is still the same call when it is
    // sent again.
    let call = AssignInput {
        dependency: Some("stage".into()),
        method: Some("carry".into()),
        parent: Some(assigned.task.to_string()),
        reference: Some("the-carry".into()),
        args: json!({"distance": 5}).as_object().unwrap().clone(),
        ..AssignInput::default()
    };
    let send = || backend::assign_with_status(&ctx, &principal, &call, AssignOrigin::default());
    let carried = send().await.unwrap();
    let args: Value = sqlx::query_scalar("SELECT args FROM facade_task WHERE id = $1")
        .bind(carried.task)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(args, json!({"x": 5}));
    assert_eq!(send().await.unwrap().task, carried.task);

    // At run time the flow's guard and lock go to the stage's own.
    let task = assigned.task.to_string();
    facade::guards::state_revision(&ctx.db, runner, &task, "stage", "position", None, &[])
        .await
        .unwrap();
    let motion = facade::messages::LockRef {
        dependency: Some("stage".into()),
        key: Some("motion".into()),
        ..Default::default()
    };
    facade::locks::asked(&ctx, runner, "r1", &task, &[motion])
        .await
        .unwrap();
    let asked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM facade_lockrequest WHERE task_id = $1")
            .bind(assigned.task)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(asked, 1, "the request for `motion` was refused");
}
