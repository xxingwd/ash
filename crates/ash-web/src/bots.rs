//! Bot and native account management over the trusted local REST boundary.
#[path = "bot_management.rs"]
pub(crate) mod flat;
use crate::{ApiError, WebState};
use ash_app::{
    BotConfiguration, BotProfile, BotSchedule, ScheduleAction, ScheduleConfig, ScheduleRun,
    ScheduleRunPage,
};
use ash_core::{ProjectId, SessionId};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateBotRequest {
    id: SessionId,
    config: BotSettings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BotSettings {
    name: String,
    model: Option<String>,
    allowed_projects: Vec<ProjectId>,
    enabled: Option<bool>,
}

impl BotSettings {
    fn into_configuration(self) -> Result<BotConfiguration, ApiError> {
        Ok(BotConfiguration {
            name: self.name,
            model: self.model,
            profile: BotProfile::builtin()?,
            allowed_projects: self.allowed_projects,
            enabled: self.enabled.unwrap_or(true),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateBotRequest {
    config: BotSettings,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevisionQuery {
    expected_revision: u64,
}

#[derive(Serialize)]
pub(super) struct BotSchedulesResponse {
    schedules: Vec<BotSchedule>,
}

pub(super) async fn bot_schedules(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<BotSchedulesResponse>, ApiError> {
    let schedules = state.app.bot_schedules(session_id(&id)?).await?;
    Ok(Json(BotSchedulesResponse { schedules }))
}

pub(super) async fn create_bot_schedule(
    State(state): State<WebState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(config): Json<ScheduleConfig>,
) -> Result<Json<BotSchedule>, ApiError> {
    if matches!(config.action, ScheduleAction::Script { .. }) && !script_confirmed(&headers) {
        return Err(ApiError::Forbidden(
            "script schedules require X-Ash-Confirm-Script: true".into(),
        ));
    }
    state
        .app
        .create_bot_schedule(session_id(&id)?, config)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateBotScheduleRequest {
    config: ScheduleConfig,
    expected_revision: u64,
}

pub(super) async fn update_bot_schedule(
    State(state): State<WebState>,
    Path((id, schedule_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<UpdateBotScheduleRequest>,
) -> Result<Json<BotSchedule>, ApiError> {
    state
        .app
        .update_bot_schedule_with_confirmation(
            session_id(&id)?,
            schedule_id
                .parse()
                .map_err(|_| ApiError::BadRequest("invalid schedule id".into()))?,
            request.config,
            request.expected_revision,
            script_confirmed(&headers),
        )
        .await
        .map(Json)
        .map_err(ApiError::from)
}

fn script_confirmed(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all("x-ash-confirm-script").iter();
    values.next().is_some_and(|value| value == "true") && values.next().is_none()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScheduleRunsQuery {
    before: Option<i64>,
}

pub(super) async fn bot_schedule_runs(
    State(state): State<WebState>,
    Path((id, schedule_id)): Path<(String, String)>,
    Query(query): Query<ScheduleRunsQuery>,
) -> Result<Json<ScheduleRunPage>, ApiError> {
    state
        .app
        .bot_schedule_runs(
            session_id(&id)?,
            schedule_id
                .parse()
                .map_err(|_| ApiError::BadRequest("invalid schedule id".into()))?,
            query.before,
        )
        .await
        .map(Json)
        .map_err(ApiError::from)
}

pub(super) async fn bot_schedule_run(
    State(state): State<WebState>,
    Path((id, schedule_id, scheduled_at)): Path<(String, String, i64)>,
) -> Result<Json<ScheduleRun>, ApiError> {
    state
        .app
        .bot_schedule_run(
            session_id(&id)?,
            schedule_id
                .parse()
                .map_err(|_| ApiError::BadRequest("invalid schedule id".into()))?,
            scheduled_at,
        )
        .await
        .map(Json)
        .map_err(ApiError::from)
}

pub(super) async fn delete_bot_schedule(
    State(state): State<WebState>,
    Path((id, schedule_id)): Path<(String, String)>,
    Query(query): Query<RevisionQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .app
        .delete_bot_schedule(
            session_id(&id)?,
            schedule_id
                .parse()
                .map_err(|_| ApiError::BadRequest("invalid schedule id".into()))?,
            query.expected_revision,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn session_id(value: &str) -> Result<SessionId, ApiError> {
    value
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid bot id".into()))
}
