//! Local HTTP resources and a JSON-RPC WebSocket client boundary.
mod assets;
mod attachments;
mod bots;
mod channels;
mod dto;
mod feishu_ws;
mod qq;
mod rpc;
mod settings;
mod terminal;
#[cfg(test)]
mod tests;
mod weixin;
mod weixin_login;
mod workspace;
use anyhow::Context;
use ash_app::{App, Project};
use axum::{
    extract::Request,
    http::{header, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    serve::ListenerExt,
    Json, Router,
};
use serde::Serialize;
use std::{net::SocketAddr, path::PathBuf, sync::Arc};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
#[derive(Clone)]
struct WebState {
    app: Arc<App>,
    shutdown: CancellationToken,
    terminal_slots: Arc<tokio::sync::Semaphore>,
    read_slots: Arc<tokio::sync::Semaphore>,
    outbox: Arc<Notify>,
    inbound: Arc<Notify>,
    weixin_login: Arc<weixin_login::Flows>,
}
impl WebState {
    fn new(app: Arc<App>, shutdown: CancellationToken) -> Self {
        Self {
            app,
            shutdown,
            terminal_slots: Arc::new(tokio::sync::Semaphore::new(8)),
            read_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            outbox: Arc::new(Notify::new()),
            inbound: Arc::new(Notify::new()),
            weixin_login: Arc::default(),
        }
    }
}
#[derive(Debug)]
enum ApiError {
    BadRequest(String),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
    PayloadTooLarge(String),
    Unavailable(String),
    Internal(anyhow::Error),
}
impl ApiError {
    fn internal(error: impl Into<anyhow::Error>) -> Self {
        match error.into().downcast::<ash_core::AshError>() {
            Ok(error) => Self::from(error),
            Err(error) => Self::Internal(error),
        }
    }
}
impl From<ash_core::AshError> for ApiError {
    fn from(error: ash_core::AshError) -> Self {
        let message = error.to_string();
        match error {
            ash_core::AshError::App(ash_core::AppError::NotFound) => Self::NotFound(message),
            ash_core::AshError::App(ash_core::AppError::Forbidden) => Self::Forbidden(message),
            ash_core::AshError::App(
                ash_core::AppError::PayloadTooLarge | ash_core::AppError::ItemTooLarge { .. },
            ) => Self::PayloadTooLarge(message),
            ash_core::AshError::App(
                ash_core::AppError::Overloaded | ash_core::AppError::StorageUnavailable,
            ) => Self::Unavailable(message),
            ash_core::AshError::App(
                ash_core::AppError::Conflict
                | ash_core::AppError::Busy
                | ash_core::AppError::OutcomeUnknown,
            ) => Self::Conflict(message),
            ash_core::AshError::Config(_) => Self::BadRequest(message),
            other => Self::Internal(other.into()),
        }
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Forbidden(message) => (StatusCode::FORBIDDEN, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
            Self::PayloadTooLarge(message) => (StatusCode::PAYLOAD_TOO_LARGE, message),
            Self::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
            Self::Internal(error) => {
                tracing::error!(%error, "web request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal server error".into(),
                )
            }
        };
        (status, Json(ErrorResponse { error: message })).into_response()
    }
}
#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}
pub fn router(app: Arc<App>) -> Router {
    router_with_state(WebState::new(app, CancellationToken::new()))
}
fn router_with_state(state: WebState) -> Router {
    Router::new()
        .route(
            "/api/health",
            get(|| async { Json(serde_json::json!({"status":"ok"})) }),
        )
        .route("/rpc", get(rpc::upgrade))
        .route("/api/session/attachment", get(attachments::read))
        .route("/api/profiles", get(settings::profiles))
        .route("/api/bots", get(bots::bots).post(bots::create_bot))
        .route("/api/bots/resources", get(bots::bot_resources))
        .route(
            "/api/bots/{id}",
            get(bots::bot)
                .put(bots::update_bot)
                .delete(bots::delete_bot),
        )
        .route("/api/bots/{id}/pause", post(bots::pause_bot))
        .route("/api/bots/{id}/resume", post(bots::resume_bot))
        .route("/api/bots/{id}/deliveries", get(bots::bot_deliveries))
        .route(
            "/api/bots/{id}/schedules",
            get(bots::bot_schedules).post(bots::create_bot_schedule),
        )
        .route(
            "/api/bots/{id}/schedules/{schedule_id}",
            axum::routing::put(bots::update_bot_schedule).delete(bots::delete_bot_schedule),
        )
        .route(
            "/api/bots/{id}/schedules/{schedule_id}/runs",
            get(bots::bot_schedule_runs),
        )
        .route(
            "/api/bots/{id}/schedules/{schedule_id}/runs/{scheduled_at}",
            get(bots::bot_schedule_run),
        )
        .route("/api/bot-sessions/{id}/bot", get(bots::bot_for_session))
        .route(
            "/api/bots/{id}/accounts",
            get(bots::accounts).post(bots::save_account),
        )
        .route(
            "/api/bots/{id}/accounts/{account_id}",
            delete(bots::delete_account),
        )
        .route("/api/bots/{id}/weixin-login", post(weixin_login::start))
        .route(
            "/api/bots/{id}/weixin-login/{flow_id}",
            get(weixin_login::poll).delete(weixin_login::cancel),
        )
        .route("/api/channels", get(bots::channels))
        .route("/api/deliveries/{id}/retry", post(bots::retry_delivery))
        .route(
            "/api/settings/models",
            get(settings::models).put(settings::save_models),
        )
        .route("/api/settings/models/discover", post(settings::discover))
        .route(
            "/api/settings/extensions",
            get(settings::extensions).put(settings::save_extensions),
        )
        .route(
            "/api/settings/skills",
            get(settings::skills).post(settings::install_skills),
        )
        .route("/api/settings/skills/reload", post(settings::reload_skills))
        .route("/api/workspace/tree", get(workspace::tree))
        .route("/api/workspace/path", get(workspace::path_info))
        .route("/api/workspace/file", get(workspace::file))
        .route("/api/workspace/git", get(workspace::git_status))
        .route("/api/workspace/git/log", get(workspace::git_log))
        .route("/api/workspace/git/commit", get(workspace::git_commit))
        .route("/api/workspace/git/diff", get(workspace::git_diff))
        .route("/api/workspace/edit-diff", post(workspace::edit_diff))
        .route("/api/workspace/terminal", get(terminal::upgrade))
        .fallback(assets::asset)
        .layer(middleware::from_fn(same_origin))
        .with_state(state)
}
async fn same_origin(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let cross_site = headers
        .get("sec-fetch-site")
        .is_some_and(|value| value == "cross-site");
    let foreign_origin = headers.get(header::ORIGIN).is_some_and(|origin| {
        let origin = origin
            .to_str()
            .ok()
            .and_then(|value| value.parse::<Uri>().ok());
        let host = headers
            .get(header::HOST)
            .and_then(|host| host.to_str().ok());
        match (origin, host) {
            (Some(origin), Some(host)) => {
                !matches!(origin.scheme_str(), Some("http" | "https"))
                    || origin.authority().map(|authority| authority.as_str()) != Some(host)
            }
            _ => true,
        }
    });
    if cross_site || foreign_origin {
        return (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "cross-origin requests are not allowed".into(),
            }),
        )
            .into_response();
    }
    next.run(request).await
}

/// Serve until Ctrl-C, closing long-lived event streams before draining HTTP requests.
pub async fn serve(app: Arc<App>, listener: TcpListener) -> anyhow::Result<()> {
    let address = listener.local_addr().context("read web listener address")?;
    tracing::info!(%address, "web server listening");
    let listener = listener.tap_io(|stream| {
        if let Err(error) = stream.set_nodelay(true) {
            tracing::warn!(%error, "cannot disable TCP buffering for interactive traffic");
        }
    });
    let shutdown = CancellationToken::new();
    let state = WebState::new(app, shutdown.clone());
    let outbox = channels::start_outbox(state.clone()).context("build platform HTTP client")?;
    let inbound = channels::start_inbound(state.clone());
    let graceful = shutdown.clone();
    let served = axum::serve(listener, router_with_state(state))
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            graceful.cancel();
        })
        .await;
    shutdown.cancel();
    inbound.await.context("join channel inbound host")?;
    outbox.await.context("join channel outbox")?;
    served.context("web server stopped")
}

async fn registered_project(app: &App, directory: PathBuf) -> Result<Project, ApiError> {
    let directory = tokio::fs::canonicalize(directory)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    app.registered_workspace(directory)
        .await
        .map_err(|error| match error {
            ash_core::AshError::App(ash_core::AppError::NotFound) => {
                ApiError::NotFound("project is not registered".into())
            }
            other => ApiError::from(other),
        })
}
/// Parse an IPv4 or IPv6 bind address (IP literals only).
pub fn local_addr(host: &str, port: u16) -> anyhow::Result<SocketAddr> {
    host.parse::<std::net::IpAddr>()
        .map(|host| SocketAddr::new(host, port))
        .context("invalid web bind address")
}

/// Generate the public browser contract from the Rust wire types.
pub fn export_protocol_types() -> String {
    dto::typescript()
}
