//! Bot and native account management over the trusted local REST boundary.
use crate::{ApiError, WebState};
use ash_app::{
    BotAutoAccount, BotConfiguration, BotProfile, BotSchedule, BotView, ChannelConfiguration,
    ChannelDelivery, ChannelTransport, CreateBot, ScheduleAction, ScheduleConfig, ScheduleRun,
    ScheduleRunPage,
};
use ash_core::{ProjectId, SessionId};
use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct BotsResponse {
    bots: Vec<BotView>,
}

pub(super) async fn bots(State(state): State<WebState>) -> Result<Json<BotsResponse>, ApiError> {
    let bots = state.app.bots().await.map_err(ApiError::from)?;
    Ok(Json(BotsResponse { bots }))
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

pub(super) async fn bot_for_session(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<BotView>, ApiError> {
    Ok(Json(state.app.bot_for_thread(session_id(&id)?).await?))
}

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

pub(super) async fn create_bot(
    State(state): State<WebState>,
    Json(create): Json<CreateBotRequest>,
) -> Result<Json<BotView>, ApiError> {
    state
        .app
        .create_bot(CreateBot {
            id: create.id,
            config: create.config.into_configuration()?,
        })
        .await
        .map(Json)
        .map_err(ApiError::from)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateBotRequest {
    config: BotSettings,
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
        .update_bot(
            id,
            request.config.into_configuration()?,
            request.expected_revision,
        )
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResourcesQuery {
    project_id: Option<ProjectId>,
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

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ChannelTransportView {
    Feishu { app_id: String },
    Qq { app_id: String },
    Weixin { bot_id: String },
}

impl ChannelTransportView {
    fn from_transport(transport: ChannelTransport) -> Option<Self> {
        Some(match transport {
            ChannelTransport::Local => return None,
            ChannelTransport::Feishu { app_id } => Self::Feishu { app_id },
            ChannelTransport::Qq { app_id } => Self::Qq { app_id },
            ChannelTransport::Weixin { bot_id } => Self::Weixin { bot_id },
        })
    }

    fn into_transport(self) -> ChannelTransport {
        match self {
            Self::Feishu { app_id } => ChannelTransport::Feishu {
                app_id: app_id.trim().to_owned(),
            },
            Self::Qq { app_id } => ChannelTransport::Qq {
                app_id: app_id.trim().to_owned(),
            },
            Self::Weixin { bot_id } => ChannelTransport::Weixin {
                bot_id: bot_id.trim().to_owned(),
            },
        }
    }
}

fn credential_saved(transport: &ChannelTransport, versions: &BTreeMap<String, String>) -> bool {
    transport
        .account_id()
        .is_some_and(|account| versions.contains_key(&account))
}

#[derive(Serialize)]
pub(super) struct BotAccountView {
    transport: ChannelTransportView,
    credential_saved: bool,
}

impl BotAccountView {
    fn new(account: BotAutoAccount, versions: &BTreeMap<String, String>) -> Option<Self> {
        Some(Self {
            credential_saved: credential_saved(&account.transport, versions),
            transport: ChannelTransportView::from_transport(account.transport)?,
        })
    }
}

#[derive(Serialize)]
pub(super) struct AccountsResponse {
    accounts: Vec<BotAccountView>,
}

pub(super) async fn accounts(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Json<AccountsResponse>, ApiError> {
    let bot_id = session_id(&id)?;
    state.app.bot(bot_id).await?;
    let accounts = state.app.bot_auto_accounts().await?;
    let versions = state.app.channel_credential_versions().await?;
    Ok(Json(AccountsResponse {
        accounts: accounts
            .into_iter()
            .filter(|account| account.bot_id == bot_id)
            .filter_map(|account| BotAccountView::new(account, &versions))
            .collect(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AccountWrite {
    transport: ChannelTransportView,
    credential: Option<SecretString>,
}

pub(super) async fn save_account(
    State(state): State<WebState>,
    Path(id): Path<String>,
    body: Result<Json<AccountWrite>, JsonRejection>,
) -> Result<Json<BotAccountView>, ApiError> {
    // A JSON rejection must not echo the submitted credential.
    let Json(body) = body.map_err(|_| ApiError::BadRequest("渠道账号配置格式无效".into()))?;
    let account = BotAutoAccount {
        bot_id: session_id(&id)?,
        transport: body.transport.into_transport(),
    };
    let account = state
        .app
        .save_bot_auto_account(account, body.credential)
        .await?;
    state.inbound.notify_one();
    let versions = state.app.channel_credential_versions().await?;
    BotAccountView::new(account, &versions)
        .map(Json)
        .ok_or_else(|| ApiError::internal(anyhow::anyhow!("non-native account saved")))
}

pub(super) async fn delete_account(
    State(state): State<WebState>,
    Path((id, account_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state
        .app
        .delete_bot_auto_account(session_id(&id)?, account_id)
        .await?;
    state.inbound.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub(super) struct ChannelView {
    id: String,
    name: String,
    bot_id: SessionId,
    transport: ChannelTransportView,
    conversation: String,
    enabled: bool,
    credential_saved: bool,
}

impl ChannelView {
    fn new(
        configuration: ChannelConfiguration,
        versions: &BTreeMap<String, String>,
    ) -> Option<Self> {
        Some(Self {
            id: configuration.id,
            name: configuration.name,
            bot_id: configuration.bot_id,
            credential_saved: credential_saved(&configuration.transport, versions),
            transport: ChannelTransportView::from_transport(configuration.transport)?,
            conversation: configuration.conversation,
            enabled: configuration.enabled,
        })
    }
}

pub(super) async fn channels(
    State(state): State<WebState>,
) -> Result<Json<Vec<ChannelView>>, ApiError> {
    let configurations = state.app.channels().await?;
    let versions = state.app.channel_credential_versions().await?;
    Ok(Json(
        configurations
            .into_iter()
            .filter_map(|configuration| ChannelView::new(configuration, &versions))
            .collect(),
    ))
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

pub(super) fn session_id(value: &str) -> Result<SessionId, ApiError> {
    value
        .parse()
        .map_err(|_| ApiError::BadRequest("invalid bot id".into()))
}
