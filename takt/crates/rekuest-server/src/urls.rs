//! The routes (`rekuest/urls.py` and `asgi.py`), on two listeners. What agents and services
//! reach ([`router`]): health, the agent socket, the HookAgent intake (`/agi/http/{agent}`) and
//! hub services' signals (`/agi/signal/{service}`). What only the rekuest server reaches
//! ([`internal_router`]): health and the internal API (`/internal/…`, [`crate::internal`]).
//! Everything is served under the configuration's `force_script_name`, as Django serves it.

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{OriginalUri, Path, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};

use crate::Configuration;

/// What every handler shares: the app's context, and the configuration it came from.
pub struct AppState {
    pub configuration: Configuration,
    pub facade: facade::Context,
}

pub type Shared = Arc<AppState>;

/// `routes` under the configuration's prefix.
fn prefixed(state: Shared, routes: Router<Shared>) -> Router {
    let prefix = state
        .configuration
        .django
        .force_script_name
        .trim_matches('/')
        .to_owned();
    let routes = if prefix.is_empty() {
        routes
    } else {
        Router::new().nest(&format!("/{prefix}"), routes)
    };
    routes
        .with_state(state)
        .layer(axum::middleware::from_fn(crate::telemetry::traced))
}

/// The internal listener's routes: the internal API, and health for the server's own `ht`.
pub fn internal_router(state: Shared) -> Router {
    let routes = Router::new()
        .route("/ht", get(health))
        .merge(crate::internal::routes());
    prefixed(state, routes)
}

/// The public listener's routes. The internal API is not among them.
pub fn router(state: Shared) -> Router {
    let routes = Router::new()
        .route("/ht", get(health))
        // `agent` is the endpoint's name; `agi` is its former one, which every released agent
        // and service still asks for. Both are routes of their own: a service token is signed
        // for the path it was sent to, so one cannot be rewritten into the other.
        .route("/agent", get(agent_socket))
        .route("/agent/http/{agent_id}", post(hook_intake))
        .route("/agent/signal/{service}", post(signal_intake))
        .route("/agi", get(agent_socket))
        .route("/agi/http/{agent_id}", post(hook_intake))
        .route("/agi/signal/{service}", post(signal_intake))
        // A person's app window: its caller session (docs/session-protocol.md).
        .route("/session", get(session_socket));
    prefixed(state, routes)
}

/// The agent websocket (`re_dynamicpath(r"agi", AgentConsumer.as_asgi())`).
async fn agent_socket(State(state): State<Shared>, upgrade: WebSocketUpgrade) -> Response {
    use facade::consumers::agent_protocol::{serve, MAX_FRAME_BYTES};
    let facade = state.facade.clone();
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve(facade, socket))
}

/// A caller session: one app window's socket (`facade::session`).
async fn session_socket(State(state): State<Shared>, upgrade: WebSocketUpgrade) -> Response {
    let facade = state.facade.clone();
    upgrade.on_upgrade(move |socket| facade::session::serve(facade, socket))
}

/// The HookAgent intake (`re_dynamicpath(r"agi/http/(?P<agent_id>[^/]+)$", hook_intake)`). Any
/// other method is a 405, as Django's view answers it. The full path, script name included, is
/// what a service token is signed for.
async fn hook_intake(
    State(state): State<Shared>,
    Path(agent_id): Path<String>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (status, body) =
        facade::http_intake::hook_intake(&state.facade, &agent_id, uri.path(), &headers, &body)
            .await;
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(body)).into_response()
}

/// A hub service's signal (`re_dynamicpath(r"agi/signal/(?P<service>[^/]+)$", signal_intake)`).
async fn signal_intake(
    State(state): State<Shared>,
    Path(service): Path<String>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (status, body) =
        facade::signal_intake::signal_intake(&state.facade, &service, uri.path(), &headers, &body)
            .await;
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(body)).into_response()
}

/// Ready when Postgres and Redis both answer.
async fn health(State(state): State<Shared>) -> StatusCode {
    let db = sqlx::query("SELECT 1")
        .execute(&state.facade.db)
        .await
        .is_ok();
    let mut redis = state.facade.redis.clone();
    let redis = redis::cmd("PING")
        .query_async::<String>(&mut redis)
        .await
        .is_ok();
    if db && redis {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}
