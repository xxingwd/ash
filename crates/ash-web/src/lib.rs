//! Local HTTP resources and a JSON-RPC WebSocket client boundary.
mod assets;
mod attachments;
mod bots;
mod dto;
mod rpc;
pub use rpc::session_transport;
mod settings;
mod terminal;
#[cfg(test)]
mod tests;
mod workspace;
use anyhow::Context;
use ash_app::{App, Project};
#[cfg(test)]
use axum::routing::post;
use axum::{
    extract::Request,
    http::{header, HeaderMap, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, MethodRouter},
    serve::ListenerExt,
    Json, Router,
};
use serde::Serialize;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
#[derive(Clone)]
struct WebState {
    app: Arc<App>,
    shutdown: CancellationToken,
    terminal_slots: Arc<tokio::sync::Semaphore>,
    read_slots: Arc<tokio::sync::Semaphore>,
}
impl WebState {
    fn new(app: Arc<App>, shutdown: CancellationToken) -> Self {
        Self {
            app,
            shutdown,
            terminal_slots: Arc::new(tokio::sync::Semaphore::new(8)),
            read_slots: Arc::new(tokio::sync::Semaphore::new(4)),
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
pub fn router(app: Arc<App>) -> anyhow::Result<Router> {
    finish_model_router(
        public_routes().fallback_service(assets::service(assets::asset)),
        app,
        CancellationToken::new(),
    )
}

#[cfg(test)]
fn fixture_router(app: Arc<App>) -> Router {
    router_with_state(WebState::new(app, CancellationToken::new()))
}
/// Build an isolated router around an already-constructed flat App and an
/// explicit normal Web build directory containing `index.html`. This starts no
/// listener or background service and is not used by production startup.
#[doc(hidden)]
pub fn model_router(
    app: Arc<App>,
    dist: &Path,
    shutdown: CancellationToken,
) -> anyhow::Result<Router> {
    let assets = assets::WebAssets::load(dist)?;
    finish_model_router(with_assets(public_routes(), assets), app, shutdown)
}

fn public_routes() -> Router<WebState> {
    model_routes(get(rpc::upgrade))
        .route(
            "/api/settings/models",
            get(|| async {
                ApiError::Unavailable("model settings are unavailable on the flat host".into())
            }),
        )
        .route(
            "/api/settings/extensions",
            get(|| async {
                ApiError::Unavailable("extension settings are unavailable on the flat host".into())
            }),
        )
        .route(
            "/api/settings/skills",
            get(|| async {
                ApiError::Unavailable("skill settings are unavailable on the flat host".into())
            }),
        )
}

/// Build the flat operator UI with host settings and workspace routes enabled.
/// `authorize` must authenticate an operator on every request, including the
/// WebSocket upgrade. It must not accept unverified metadata from a client.
/// The default LAN preview does not use this constructor.
pub fn authenticated_model_router(
    app: Arc<App>,
    dist: &Path,
    shutdown: CancellationToken,
    authorize: impl Fn(&HeaderMap) -> bool + Clone + Send + Sync + 'static,
) -> anyhow::Result<Router> {
    let assets = assets::WebAssets::load(dist)?;
    finish_operator_router(
        with_assets(operator_routes(), assets),
        app,
        shutdown,
        authorize,
    )
}

/// Serve the embedded operator UI and Item protocol under the same authorization.
#[cfg(feature = "embedded-ui")]
pub fn authenticated_embedded_model_router(
    app: Arc<App>,
    shutdown: CancellationToken,
    authorize: impl Fn(&HeaderMap) -> bool + Clone + Send + Sync + 'static,
) -> anyhow::Result<Router> {
    finish_operator_router(
        operator_routes().fallback_service(assets::service(assets::asset)),
        app,
        shutdown,
        authorize,
    )
}

fn operator_routes() -> Router<WebState> {
    workspace::routes(settings::routes(model_routes(get(
        rpc::upgrade_with_trusted_settings,
    ))))
    .route("/api/workspace/terminal", get(terminal::upgrade))
}

fn finish_operator_router(
    router: Router<WebState>,
    app: Arc<App>,
    shutdown: CancellationToken,
    authorize: impl Fn(&HeaderMap) -> bool + Clone + Send + Sync + 'static,
) -> anyhow::Result<Router> {
    Ok(
        finish_model_router(router, app, shutdown)?.layer(middleware::from_fn(
            move |request: Request, next: Next| {
                let allowed = authorize(request.headers());
                async move {
                    if !allowed {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    next.run(request).await
                }
            },
        )),
    )
}

fn model_routes(rpc: MethodRouter<WebState>) -> Router<WebState> {
    bot_schedule_routes(bots::flat::routes(base_routes(rpc)))
        .route("/api/profiles", get(settings::profiles))
}

fn with_assets(router: Router<WebState>, assets: assets::WebAssets) -> Router<WebState> {
    let assets = Arc::new(assets);
    router.fallback_service(assets::service(move |uri: Uri| {
        let assets = assets.clone();
        async move { assets.response(uri) }
    }))
}

fn finish_model_router(
    router: Router<WebState>,
    app: Arc<App>,
    shutdown: CancellationToken,
) -> anyhow::Result<Router> {
    Ok(router
        .layer(middleware::from_fn(same_origin))
        .with_state(WebState::new(app, shutdown)))
}

fn base_routes(rpc: MethodRouter<WebState>) -> Router<WebState> {
    Router::new()
        .route(
            "/api/health",
            get(|| async { Json(serde_json::json!({"status":"ok"})) }),
        )
        .route("/rpc", rpc)
        .route("/api/session/attachment", get(attachments::read))
}

fn bot_schedule_routes(router: Router<WebState>) -> Router<WebState> {
    router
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
}

#[cfg(test)]
fn router_with_state(state: WebState) -> Router {
    model_routes(get(rpc::upgrade))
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
        .fallback_service(assets::service(assets::asset))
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
    let router = finish_model_router(
        public_routes().fallback_service(assets::service(assets::asset)),
        app,
        shutdown.clone(),
    )?;
    let graceful = shutdown.clone();
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            graceful.cancel();
        })
        .await;
    shutdown.cancel();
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
