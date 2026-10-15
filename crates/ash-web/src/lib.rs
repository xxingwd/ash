//! HTTP and server-sent event access to the shared Ash application runtime.
//!
//! The web layer deliberately projects the existing `App` and `Session` APIs;
//! it does not own a second session state machine. This keeps the TUI and web
//! clients observing the same actor state and event stream.

mod assets;
mod event;
mod settings;
mod terminal;
mod view;
mod workspace;

#[cfg(test)]
mod tests;

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::Context;
use ash_agent::Session;
use ash_app::{App, Project};
use ash_core::{Input, SessionId, SubmissionId};
use axum::{
    extract::{Path, Query, Request, State},
    http::{header, StatusCode, Uri},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use event::EventResponse;
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use view::{ProjectResponse, SessionResponse};

#[derive(Clone)]
struct WebState {
    app: Arc<App>,
    shutdown: CancellationToken,
    terminal_slots: Arc<tokio::sync::Semaphore>,
}

#[derive(Debug)]
enum ApiError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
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
        match error {
            ash_core::AshError::Session(_) => Self::Conflict(error.to_string()),
            ash_core::AshError::Config(_) => Self::BadRequest(error.to_string()),
            ash_core::AshError::Storage(ash_core::StorageError::AlreadyOpen { .. }) => {
                Self::Conflict(
                    "此会话正在另一个 Ash 进程中打开。请先在那里关闭会话，或新建会话。".into(),
                )
            }
            _ => Self::Internal(error.into()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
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

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitRequest {
    pub submission_id: String,
    pub input: Input,
}

#[derive(Debug, Serialize)]
struct AcceptedResponse {
    pub accepted: bool,
    pub submission_id: String,
}

/// Build the local web API and embedded browser assets.
pub fn router(app: Arc<App>) -> Router {
    router_with_shutdown(app, CancellationToken::new())
}

fn router_with_shutdown(app: Arc<App>, shutdown: CancellationToken) -> Router {
    let state = WebState {
        app,
        shutdown,
        terminal_slots: Arc::new(tokio::sync::Semaphore::new(8)),
    };
    Router::new()
        .route("/api/health", get(health))
        .route(
            "/api/settings/models",
            get(settings::models).put(settings::save_models),
        )
        .route("/api/settings/models/discover", post(settings::discover))
        .route(
            "/api/settings/extensions",
            get(settings::extensions).put(settings::save_extensions),
        )
        .route("/api/settings/skills", get(settings::skills))
        .route("/api/models", get(models).post(select_default_model))
        .route(
            "/api/sessions/{id}/model",
            get(session_model).post(select_session_model),
        )
        .route("/api/projects", get(projects).post(create_project))
        .route("/api/workspace/tree", get(workspace::tree))
        .route("/api/workspace/path", get(workspace::path_info))
        .route("/api/workspace/file", get(workspace::file))
        .route("/api/workspace/git", get(workspace::git_status))
        .route("/api/workspace/git/diff", get(workspace::git_diff))
        .route("/api/workspace/edit-diff", post(workspace::edit_diff))
        .route("/api/workspace/terminal", get(terminal::upgrade))
        .route("/api/sessions", post(new_session))
        .route("/api/sessions/{id}/view", get(session))
        .route("/api/sessions/{id}/resume", post(resume))
        .route("/api/sessions/{id}/events", get(events))
        .route("/api/sessions/{id}/messages", post(submit))
        .route("/api/sessions/{id}/cancel", post(cancel))
        .route("/api/sessions/{id}/compact", post(compact))
        .route("/api/sessions/{id}/close", post(close))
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
                origin.scheme_str() != Some("http")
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
    let shutdown = CancellationToken::new();
    axum::serve(listener, router_with_shutdown(app, shutdown.clone()))
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            shutdown.cancel();
        })
        .await
        .context("web server stopped")
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

#[derive(Serialize)]
struct ModelOptionResponse {
    id: String,
    name: String,
    provider: String,
    recent: bool,
}

#[derive(Serialize)]
struct ModelsResponse {
    current: String,
    choices: Vec<ModelOptionResponse>,
    warning: Option<String>,
}

fn model_choices(app: &App, current: String, warning: Option<String>) -> ModelsResponse {
    let choices = app
        .catalog()
        .choices(&current)
        .into_iter()
        .map(|choice| ModelOptionResponse {
            id: choice.id,
            name: choice.name,
            provider: choice.provider,
            recent: choice.recent,
        })
        .collect();
    ModelsResponse {
        current,
        choices,
        warning,
    }
}

async fn models(State(state): State<WebState>) -> Json<ModelsResponse> {
    Json(model_choices(&state.app, state.app.current_model(), None))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelRequest {
    model: String,
}

async fn select_default_model(
    State(state): State<WebState>,
    Json(request): Json<ModelRequest>,
) -> Result<Json<ModelsResponse>, ApiError> {
    state
        .app
        .catalog()
        .resolve(&request.model)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let change = state
        .app
        .select_default_model(request.model)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(model_choices(
        &state.app,
        state.app.current_model(),
        change.warning,
    )))
}

async fn session_model(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<ModelsResponse>, ApiError> {
    let session = active_session(&state.app, &id)?;
    let config = session.configuration().await.map_err(ApiError::from)?;
    Ok(Json(model_choices(
        &state.app,
        config.model.as_str().into(),
        None,
    )))
}

async fn select_session_model(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<ModelRequest>,
) -> Result<Json<ModelsResponse>, ApiError> {
    let session = active_session(&state.app, &id)?;
    state
        .app
        .catalog()
        .resolve(&request.model)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let current = request.model.clone();
    let change = state
        .app
        .select_model(&session, request.model)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(model_choices(&state.app, current, change.warning)))
}

#[derive(Default, Deserialize)]
struct ProjectQuery {
    directory: Option<PathBuf>,
}

async fn projects(
    State(state): State<WebState>,
    Query(query): Query<ProjectQuery>,
) -> Result<Json<Vec<ProjectResponse>>, ApiError> {
    // Web navigation is explicit. Do not scan every project registered by the CLI.
    let Some(directory) = query.directory else {
        return Ok(Json(Vec::new()));
    };
    let project = registered_project(&state.app, directory).await?;
    let sessions = state
        .app
        .list_sessions(&project, None)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "cannot list project sessions");
            ApiError::BadRequest(format!("无法读取此项目的会话：{error:#}"))
        })?;
    let active_sessions = state
        .app
        .active_sessions(&project)
        .iter()
        .map(|session| SessionResponse::from(&state.app.view(session)))
        .collect();
    Ok(Json(vec![ProjectResponse {
        directory: project.directory.display().to_string(),
        name: project.name,
        sessions,
        active_sessions,
    }]))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProjectRequest {
    directory: PathBuf,
    name: Option<String>,
}

async fn create_project(
    State(state): State<WebState>,
    Json(request): Json<CreateProjectRequest>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let directory = tokio::fs::canonicalize(&request.directory)
        .await
        .map_err(|error| ApiError::BadRequest(format!("无法打开项目目录：{error}")))?;
    if !tokio::fs::metadata(&directory)
        .await
        .map_err(|error| ApiError::BadRequest(format!("无法读取项目目录：{error}")))?
        .is_dir()
    {
        return Err(ApiError::BadRequest("请选择已有的项目目录。".into()));
    }
    let project = state
        .app
        .create_project(directory, request.name)
        .await
        .map_err(ApiError::internal)?;
    Ok((StatusCode::CREATED, Json(project)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectRequest {
    directory: PathBuf,
}

async fn registered_project(app: &App, directory: PathBuf) -> Result<Project, ApiError> {
    let directory = tokio::fs::canonicalize(directory)
        .await
        .map_err(|error| ApiError::BadRequest(format!("无法打开项目目录：{error}")))?;
    app.projects()
        .await
        .into_iter()
        .find(|project| project.directory == directory)
        .ok_or_else(|| ApiError::NotFound("project is not registered".into()))
}

async fn new_session(
    State(state): State<WebState>,
    Json(request): Json<ProjectRequest>,
) -> Result<(StatusCode, Json<SessionResponse>), ApiError> {
    let project = registered_project(&state.app, request.directory).await?;
    let session = state
        .app
        .new_session(&project)
        .await
        .map_err(ApiError::internal)?;
    Ok((
        StatusCode::CREATED,
        Json(SessionResponse::from(&state.app.view(&session))),
    ))
}

async fn resume(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<ProjectRequest>,
) -> Result<Json<SessionResponse>, ApiError> {
    let id = parse_session_id(&id)?;
    let project = registered_project(&state.app, request.directory).await?;
    let session = state
        .app
        .resume_session(&project, id)
        .await
        .map_err(ApiError::internal)?
        .ok_or_else(|| ApiError::NotFound(format!("saved session {id} was not found")))?;
    Ok(Json(SessionResponse::from(&state.app.view(&session))))
}

async fn session(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<SessionResponse>, ApiError> {
    let session = active_session(&state.app, &id)?;
    Ok(Json(SessionResponse::from(&state.app.view(&session))))
}

async fn submit(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<SubmitRequest>,
) -> Result<Json<AcceptedResponse>, ApiError> {
    let session = active_session(&state.app, &id)?;
    if request.submission_id.trim().is_empty() {
        return Err(ApiError::BadRequest("submission_id cannot be empty".into()));
    }
    session
        .submit_once(SubmissionId(request.submission_id.clone()), request.input)
        .await?;
    Ok(Json(AcceptedResponse {
        accepted: true,
        submission_id: request.submission_id,
    }))
}

async fn cancel(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    active_session(&state.app, &id)?.cancel_current().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn compact(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let compacted = active_session(&state.app, &id)?
        .compact(state.shutdown.child_token())
        .await?;
    Ok(Json(serde_json::json!({ "compacted": compacted })))
}

async fn close(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_session_id(&id)?;
    state
        .app
        .close_session(id)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct BaselineResponse {
    view: SessionResponse,
    summary: Option<String>,
    turns: Vec<Arc<ash_core::Turn>>,
    active: Option<ActiveResponse>,
}

#[derive(Serialize)]
struct ActiveResponse {
    input: Arc<ash_core::AcceptedInput>,
    steps: Vec<Arc<ash_core::Step>>,
}

async fn events(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, anyhow::Error>>>, ApiError> {
    let session = active_session(&state.app, &id)?;
    let observation = session.observe().await?;
    let history = observation.history;
    // Root baseline and subscription share the actor boundary; no turn can slip between them.
    let mut view = state.app.view(&session);
    view.session = history.snapshot;
    let baseline = BaselineResponse {
        view: SessionResponse::from(&view),
        summary: history.conversation.summary().map(str::to_owned),
        turns: history.conversation.turns().to_vec(),
        active: history.active.map(|active| ActiveResponse {
            input: active.input,
            steps: active.steps,
        }),
    };
    let initial = Event::default()
        .event("baseline")
        .json_data(baseline)
        .map_err(ApiError::internal)?;
    let updates = async_stream::try_stream! {
        yield initial;
        let mut events = observation.events;
        // Collaboration changes have independent actors; poll only their small state projection.
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = serde_json::to_string(&SessionResponse::from(&view))?;
        loop {
            let update = tokio::select! {
                biased;
                _ = state.shutdown.cancelled() => break,
                event = events.next() => match event {
                    Some(event) => Some(event),
                    None => break,
                },
                _ = interval.tick() => None,
            };
            match update {
                Some(Ok(event)) => yield Event::default().event("session").json_data(EventResponse::from(event))?,
                Some(Err(_)) => {
                    yield Event::default().event("resync_required").data("{}");
                    break;
                }
                None => {
                    let latest = serde_json::to_string(&SessionResponse::from(&state.app.view(&session)))?;
                    if latest != previous {
                        yield Event::default().event("snapshot").data(latest.clone());
                        previous = latest;
                    }
                }
            }
        }
    };
    Ok(Sse::new(updates).keep_alive(KeepAlive::default()))
}

fn active_session(app: &App, raw_id: &str) -> Result<Session, ApiError> {
    let id = parse_session_id(raw_id)?;
    app.session(id)
        .ok_or_else(|| ApiError::NotFound(format!("active session {id} was not found")))
}

fn parse_session_id(raw_id: &str) -> Result<SessionId, ApiError> {
    raw_id
        .parse()
        .map_err(|error| ApiError::BadRequest(format!("invalid session id: {error}")))
}

/// Parse an IPv4 or IPv6 bind address (IP literals only).
pub fn local_addr(host: &str, port: u16) -> anyhow::Result<SocketAddr> {
    host.parse::<std::net::IpAddr>()
        .map(|host| SocketAddr::new(host, port))
        .context("invalid web bind address")
}
