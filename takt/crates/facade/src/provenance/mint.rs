//! Mint the signed provenance JWT of an assignment (`facade/provenance/mint.py`).
//!
//! One token per assignment, Ed25519. RFC-registered claims keep their names; rekuest's own are
//! three-letter symbols:
//!
//! | claim | meaning |
//! |---|---|
//! | `iss` | the provenance issuer |
//! | `aud` | list of target services (`Implementation.provenance_audience`) |
//! | `sub` | the immediate causer of this hop (the request principal) |
//! | `act.sub`, `act.cid` | the executing agent's user sub and OAuth client id |
//! | `iat`, `exp`, `jti` | issued at, expiry (`TOKEN_TTL_SECONDS`), a fresh uuid4 |
//! | `tsk`, `ptk`, `rtk` | this task, its parent (null for a root), its root (== `tsk` for a root) |
//! | `rcb` | root caused by: the human at the root of the tree |
//! | `org` | the organization the task runs in, `"<iss>#<org>"` |
//! | `ahs`, `aha` | the args hash (`canonical`) and how it was computed |
//! | `arg` | the args themselves, absent past [`MAX_ARGS_BYTES`] (`ahs` still binds them) |
//! | `aid`, `ach`, `anm` | the action that ran: its id here, its hash (the same function on any instance), its name when assigned |

use serde_json::{json, Map, Value};
use sqlx::PgConnection;

use crate::caller_context::CallerContext;
use crate::provenance::{canonical, keys, principal};
use crate::settings::{ProvenanceSettings, Settings};

/// The most the `arg` claim may hold, in bytes of canonical args. The token travels in a request
/// header, which proxies cap at about 8 KB; base64 adds a third.
pub const MAX_ARGS_BYTES: usize = 4096;

/// `WITH ... root AS (...)`: the root of the tree of task `$1` and who called it, as a [`Root`]
/// reads them. The depth guards against a corrupt parent cycle (`_MAX_LINEAGE_DEPTH`).
pub const WITH_ROOT: &str = "WITH RECURSIVE up AS (
        SELECT id, parent_id, caller_id, 0 AS depth FROM facade_task WHERE id = $1
        UNION ALL
        SELECT t.id, t.parent_id, t.caller_id, up.depth + 1
          FROM up JOIN facade_task t ON t.id = up.parent_id WHERE up.depth < 256
     ), root AS (
        SELECT up.id AS root_task, u.sub AS root_sub,
               (SELECT jsonb_agg(m.roles ORDER BY m.id) FROM authentikate_membership m
                 WHERE m.user_id = c.user_id AND m.organization_id = c.organization_id) AS root_roles
          FROM up LEFT JOIN facade_caller c ON c.id = up.caller_id
          LEFT JOIN authentikate_user u ON u.id = c.user_id
         ORDER BY up.depth DESC LIMIT 1
     )";

/// The root of a task's tree and who called it: the human everything under it is done for.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Root {
    #[sqlx(rename = "root_task")]
    pub task: i64,
    /// The user who called it; None when the root's caller is gone.
    #[sqlx(rename = "root_sub")]
    pub sub: Option<String>,
    /// The roles of that user's memberships, one list per membership.
    #[sqlx(rename = "root_roles")]
    pub roles: Option<Value>,
}

impl Root {
    /// The root of `task`'s tree.
    pub async fn of(conn: &mut PgConnection, task: i64) -> Result<Self, sqlx::Error> {
        sqlx::query_as(&format!("{WITH_ROOT} SELECT * FROM root"))
            .bind(task)
            .fetch_one(conn)
            .await
    }

    /// The root `task` that `ctx` is creating right now.
    pub fn created_by(ctx: &CallerContext, task: i64) -> Self {
        Self {
            task,
            sub: Some(ctx.user_sub.clone()),
            roles: Some(json!([ctx.roles])),
        }
    }

    fn is_human(&self, settings: &ProvenanceSettings) -> bool {
        let roles = principal::roles_of(self.roles.as_ref());
        self.sub.is_some() && principal::is_human_by_roles(settings, &roles)
    }
}

/// What the mint reads of a task: its row need not be written yet.
#[derive(Debug, Clone)]
pub struct MintTask<'a> {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub args: &'a Map<String, Value>,
}

/// What the mint reads of the implementation that runs a task, and of its agent.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Executor {
    pub needs_token: bool,
    #[sqlx(rename = "provenance_audience")]
    pub audience: Option<Value>,
    pub agent_sub: String,
    pub agent_client_id: String,
    pub action_id: i64,
    pub action_hash: String,
    pub action_name: String,
}

impl Executor {
    pub async fn load(
        conn: &mut PgConnection,
        implementation: i64,
        agent: i64,
    ) -> Result<Self, sqlx::Error> {
        sqlx::query_as(
            "SELECT i.needs_token, i.provenance_audience, u.sub AS agent_sub,
                    c.client_id AS agent_client_id, ac.id AS action_id, ac.hash AS action_hash,
                    ac.name AS action_name
               FROM facade_implementation i
               JOIN facade_action ac ON ac.id = i.action_id
               JOIN facade_agent a ON a.id = $2
               JOIN authentikate_user u ON u.id = a.user_id
               JOIN authentikate_client c ON c.id = a.client_id
              WHERE i.id = $1",
        )
        .bind(implementation)
        .bind(agent)
        .fetch_one(conn)
        .await
    }
}

/// Provenance refused: a non-human root under a strict policy, or no key to sign with
/// (`ValueError`, `ImproperlyConfigured`). The assign is refused.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct MintError(pub String);

/// Who assigned a task: the user at the root of its tree, the same for every task it delegated
/// to however deep (the token's `rcb`, the Assign's `assigner`). For a root (`None`) it is its
/// caller.
pub fn assigner(root: Option<&Root>, caller_sub: &str) -> Option<String> {
    match root {
        None => Some(caller_sub.to_owned()),
        Some(root) => root.sub.clone(),
    }
}

/// Mint the token for `task`, or `None` to skip: the implementation opts out (`needs_token`),
/// or the root cannot be confirmed human under a lenient policy.
///
/// `root` is the root of its tree, `None` when it is one itself. The actor's client (`act.cid`)
/// is `presenter` when given: a person's agent acts through whatever app they use, not the
/// agent's own client.
pub fn mint_token(
    settings: &Settings,
    task: &MintTask<'_>,
    executor: &Executor,
    root: Option<&Root>,
    ctx: &CallerContext,
    presenter: Option<&str>,
) -> Result<Option<String>, MintError> {
    if !executor.needs_token {
        return Ok(None);
    }
    let provenance = &settings.provenance;
    let sub = ctx.user_sub.clone();
    let (root, root_caused_by, root_human) = match root {
        None => (
            task.id,
            Some(sub.clone()),
            principal::is_human_by_roles(provenance, &ctx.roles),
        ),
        Some(root) => (root.task, root.sub.clone(), root.is_human(provenance)),
    };

    if !root_human {
        let message = format!(
            "Refusing to mint provenance token for task {}: root principal (root_caused_by={}) is not an accountable human.",
            task.id,
            root_caused_by.as_deref().unwrap_or("None")
        );
        if provenance.strict {
            return Err(MintError(message));
        }
        tracing::warn!("{message}");
        return Ok(None);
    }

    let Some(key) = settings.instance_key.as_deref() else {
        return Err(MintError(
            "No provenance private key configured (instance.private_key): a static Ed25519 key is required so tokens verify across process restarts and replicas.".into(),
        ));
    };
    let now = chrono::Utc::now().timestamp();
    let audience = match &executor.audience {
        Some(services @ Value::Array(_)) => services.clone(),
        _ => json!([]),
    };
    let mut claims = json!({
        "iss": provenance.issuer,
        "aud": audience,
        "sub": sub,
        "act": {"sub": executor.agent_sub, "cid": presenter.unwrap_or(&executor.agent_client_id)},
        "iat": now,
        "exp": now + provenance.token_ttl.as_secs() as i64,
        "jti": uuid::Uuid::new_v4().to_string(),
        "tsk": task.id.to_string(),
        "ptk": task.parent_id.map(|p| p.to_string()),
        "rtk": root.to_string(),
        "rcb": root_caused_by,
        "org": ctx.organization_identifier,
        "ahs": canonical::args_hash(task.args),
        "aha": canonical::algorithm(),
        "aid": executor.action_id.to_string(),
        "ach": executor.action_hash,
        "anm": executor.action_name,
    });
    if canonical::canonicalize_args(task.args).len() <= MAX_ARGS_BYTES {
        claims["arg"] = Value::Object(task.args.clone());
    }
    let header = json!({"alg": keys::ALGORITHM, "kid": key.kid(), "typ": "JWT"});
    Ok(Some(key.sign_jwt(&header, &claims)))
}
