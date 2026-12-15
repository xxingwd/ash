//! Local Bot main-session management on the flat App. No channel routes.
use super::{session_id, CreateBotRequest, RevisionQuery, UpdateBotRequest};
use crate::{dto, session_transport::SessionProjection, ApiError, WebState};
use ash_app::{BotConfiguration, BotView, CreateBot};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use serde::Serialize;
use serde_json::Value;

#[cfg(test)]
#[path = "bot_rest_tests.rs"]
mod tests;

#[derive(Serialize)]
struct Bot<'a> {
    #[serde(flatten)]
    projection: SessionProjection<'a>,
    configuration: &'a BotConfiguration,
    workspace: dto::Project,
    dispatch_enabled: bool,
}

impl<'a> From<&'a BotView> for Bot<'a> {
    fn from(view: &'a BotView) -> Self {
        Self {
            projection: view.session.as_ref().into(),
            configuration: &view.configuration,
            workspace: (&view.workspace).into(),
            dispatch_enabled: view.dispatch_enabled,
        }
    }
}

fn response(view: BotView) -> Result<Json<Value>, ApiError> {
    serde_json::to_value(Bot::from(&view))
        .map(Json)
        .map_err(ApiError::internal)
}

pub(crate) fn routes(router: Router<WebState>) -> Router<WebState> {
    router
        .route("/api/bots", get(list).post(create))
        .route("/api/bots/{id}", get(read).put(update).delete(remove))
        .route("/api/bots/{id}/pause", post(pause))
        .route("/api/bots/{id}/resume", post(resume))
}

async fn list(State(state): State<WebState>) -> Result<Json<Value>, ApiError> {
    #[derive(Serialize)]
    struct List<'a> {
        bots: Vec<Bot<'a>>,
    }
    let bots = state.app.bots().await?;
    serde_json::to_value(List {
        bots: bots.iter().map(Bot::from).collect(),
    })
    .map(Json)
    .map_err(ApiError::internal)
}

async fn read(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    response(state.app.bot(session_id(&id)?).await?)
}

async fn create(
    State(state): State<WebState>,
    Json(request): Json<CreateBotRequest>,
) -> Result<Json<Value>, ApiError> {
    let value = CreateBot {
        id: request.id,
        config: request.config.into_configuration()?,
    };
    response(state.app.create_bot(value).await?)
}

async fn update(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateBotRequest>,
) -> Result<Json<Value>, ApiError> {
    let config = request.config.into_configuration()?;
    response(
        state
            .app
            .update_bot(session_id(&id)?, config, request.expected_revision)
            .await?,
    )
}

async fn remove(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Query(query): Query<RevisionQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .app
        .delete_bot(session_id(&id)?, query.expected_revision)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pause(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    response(state.app.set_bot_enabled(session_id(&id)?, false).await?)
}

async fn resume(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    response(state.app.set_bot_enabled(session_id(&id)?, true).await?)
}
