//! Bot management and local channel input over the trusted local REST boundary.
use crate::{ApiError, WebState};
use ash_agent::Profile;
use ash_app::{
    BotConfiguration, BotView, ChannelConfiguration, ChannelDelivery, ChannelInput, ChannelReceipt,
    ChannelTransport, CreateBot,
};
use ash_core::{ProjectId, SessionId};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};

const BUILTIN_PROFILES: [&str; 4] = ["bot", "default", "explore", "review"];

#[derive(Serialize)]
pub(super) struct BotsResponse {
    bots: Vec<BotView>,
    profiles: Vec<Profile>,
}

pub(super) async fn bots(State(state): State<WebState>) -> Result<Json<BotsResponse>, ApiError> {
    let bots = state.app.bots().await.map_err(ApiError::from)?;
    let profiles = BUILTIN_PROFILES
        .into_iter()
        .map(Profile::builtin)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ApiError::internal)?;
    Ok(Json(BotsResponse { bots, profiles }))
}

pub(super) async fn bot(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<BotView>, ApiError> {
    state
        .app
        .bot(session_id(&id)?)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

pub(super) async fn create_bot(
    State(state): State<WebState>,
    Json(create): Json<CreateBot>,
) -> Result<Json<BotView>, ApiError> {
    state
        .app
        .create_bot(create)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateBotRequest {
    config: BotConfiguration,
    expected_revision: u64,
}

pub(super) async fn update_bot(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateBotRequest>,
) -> Result<Json<BotView>, ApiError> {
    let id = session_id(&id)?;
    state
        .app
        .update_bot(id, request.config, request.expected_revision)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

pub(super) async fn pause_bot(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<BotView>, ApiError> {
    let id = session_id(&id)?;
    state
        .app
        .set_bot_enabled(id, false)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

pub(super) async fn resume_bot(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<BotView>, ApiError> {
    let id = session_id(&id)?;
    state
        .app
        .set_bot_enabled(id, true)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevisionQuery {
    expected_revision: u64,
}

pub(super) async fn delete_bot(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Query(query): Query<RevisionQuery>,
) -> Result<StatusCode, ApiError> {
    let id = session_id(&id)?;
    state
        .app
        .delete_bot(id, query.expected_revision)
        .await
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResourcesQuery {
    project_id: ProjectId,
}

pub(super) async fn bot_resources(
    State(state): State<WebState>,
    Query(query): Query<ResourcesQuery>,
) -> Result<Json<ash_app::BotResources>, ApiError> {
    state
        .app
        .bot_resources(query.project_id)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

pub(super) async fn channels(
    State(state): State<WebState>,
) -> Result<Json<Vec<ChannelConfiguration>>, ApiError> {
    state.app.channels().await.map(Json).map_err(ApiError::from)
}

pub(super) async fn save_channel(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(configuration): Json<ChannelConfiguration>,
) -> Result<Json<ChannelConfiguration>, ApiError> {
    if configuration.id != id {
        return Err(ApiError::BadRequest(
            "channel id does not match the request path".into(),
        ));
    }
    state
        .app
        .save_channel(configuration.clone())
        .await
        .map_err(ApiError::from)?;
    Ok(Json(configuration))
}

pub(super) async fn delete_channel(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.app.delete_channel(id).await.map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Local ingress is reachable only through the native same-origin boundary and
/// only for an explicitly local channel. Feishu traffic never uses this route.
pub(super) async fn channel_input(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(input): Json<ChannelInput>,
) -> Result<Json<ChannelReceipt>, ApiError> {
    let configuration = state
        .app
        .channel(id.clone())
        .await
        .map_err(ApiError::from)?;
    if !matches!(configuration.transport, ChannelTransport::Local) {
        return Err(ApiError::BadRequest(
            "only local channels accept native input".into(),
        ));
    }
    let receipt = state
        .app
        .receive_channel(id, input)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(receipt))
}

pub(super) async fn bot_deliveries(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Query(query): Query<ash_app::DeliveryQuery>,
) -> Result<Json<ash_app::DeliveryPage>, ApiError> {
    state
        .app
        .delivery_page(session_id(&id)?, query)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RetryRequest {
    #[serde(default)]
    allow_unknown: bool,
}

/// Retry a known-failed delivery. Unknown outcomes require an explicit
/// `allow_unknown` acknowledgement so a normal retry can never duplicate a
/// message that may already have been sent.
pub(super) async fn retry_delivery(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<RetryRequest>,
) -> Result<Json<ChannelDelivery>, ApiError> {
    let delivery = if request.allow_unknown {
        state.app.retry_unknown_delivery(id).await
    } else {
        state.app.retry_delivery(id).await
    }
    .map_err(ApiError::from)?;
    state.outbox.notify_one();
    Ok(Json(delivery))
}

fn session_id(value: &str) -> Result<SessionId, ApiError> {
    value
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid bot id".into()))
}
