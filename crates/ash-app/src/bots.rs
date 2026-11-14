use crate::SessionView;
use ash_agent::Profile;
use ash_core::{Input, MessageId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct BotView {
    pub session: SessionView,
    pub enabled: bool,
    pub model_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotConfiguration {
    pub name: String,
    pub profile: Profile,
    pub model: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChannelTransport {
    Local,
    Feishu {
        app_id: String,
        app_secret_env: String,
        verification_token_env: String,
        bot_open_id: String,
    },
    Qq {
        app_id: String,
        app_secret_env: String,
    },
    Weixin {
        bot_token_env: String,
        bot_id: String,
    },
}

impl ChannelTransport {
    /// Stable platform account identity; credential rotation does not reset its cursor.
    pub fn account_id(&self) -> Option<String> {
        match self {
            Self::Qq { app_id, .. } => Some(format!("qq:{app_id}")),
            Self::Weixin { bot_id, .. } => Some(format!("weixin:{bot_id}")),
            Self::Local | Self::Feishu { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfiguration {
    pub id: String,
    pub name: String,
    pub bot_id: SessionId,
    pub transport: ChannelTransport,
    pub conversation: String,
    pub allowed_senders: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelInput {
    pub external_id: String,
    pub conversation: String,
    pub sender: String,
    #[serde(default)]
    pub reply_context: Option<String>,
    pub input: Input,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelReceipt {
    pub message_id: MessageId,
    pub fresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Sending,
    Sent,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelDelivery {
    pub id: String,
    pub channel_id: String,
    pub input_id: MessageId,
    pub external_id: String,
    pub conversation: String,
    // Platform reply capabilities stay inside the host, not browser/tool output.
    #[serde(skip_serializing)]
    pub reply_context: Option<String>,
    pub sequence: u32,
    pub text: String,
    pub state: DeliveryState,
    pub attempts: u32,
    pub receipt: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeliveryOutcome {
    Sent { receipt: String },
    Failed { error: String },
    Unknown { error: String },
}

impl DeliveryOutcome {
    pub fn sent(receipt: impl Into<String>) -> Self {
        Self::Sent {
            receipt: delivery_detail(receipt.into()),
        }
    }

    pub fn failed(error: impl Into<String>) -> Self {
        Self::Failed {
            error: delivery_detail(error.into()),
        }
    }

    pub fn unknown(error: impl Into<String>) -> Self {
        Self::Unknown {
            error: delivery_detail(error.into()),
        }
    }

    pub fn state(&self) -> DeliveryState {
        match self {
            Self::Sent { .. } => DeliveryState::Sent,
            Self::Failed { .. } => DeliveryState::Failed,
            Self::Unknown { .. } => DeliveryState::Unknown,
        }
    }

    pub fn receipt(&self) -> Option<&str> {
        match self {
            Self::Sent { receipt } => Some(receipt),
            Self::Failed { .. } | Self::Unknown { .. } => None,
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Sent { .. } => None,
            Self::Failed { error } | Self::Unknown { error } => Some(error),
        }
    }

    pub(crate) fn bounded(self) -> Self {
        match self {
            Self::Sent { receipt } => Self::sent(receipt),
            Self::Failed { error } => Self::failed(error),
            Self::Unknown { error } => Self::unknown(error),
        }
    }
}

fn delivery_detail(mut value: String) -> String {
    const LIMIT: usize = 8 * 1024;
    if value.len() > LIMIT {
        let mut boundary = LIMIT;
        while !value.is_char_boundary(boundary) {
            boundary -= 1;
        }
        value.truncate(boundary);
    }
    value
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryQuery {
    pub before: Option<i64>,
    pub state: Option<DeliveryState>,
}

#[derive(Debug, Serialize)]
pub struct DeliveryPage {
    pub items: Vec<ChannelDelivery>,
    pub next: Option<String>,
}

// Bot identity is its existing root SessionId; no second Agent lifecycle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CreateBot {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub config: BotConfiguration,
}

use crate::{
    runtime::{Command, DeleteReply, Reply, Runtime},
    storage::Result,
    App, Change,
};
use ash_core::{AppError, AshError};

#[derive(Debug, Clone, Serialize)]
pub struct BotResources {
    pub skills: Vec<ash_core::SkillEntry>,
    pub mcp_servers: Vec<BotMcpResource>,
    pub tools: Vec<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct BotMcpResource {
    pub name: String,
    pub enabled: bool,
}

pub(crate) enum BotCommand {
    List(Reply<Vec<BotView>>),
    Get(SessionId, Reply<BotView>),
    Create(CreateBot, Reply<BotView>),
    Update(SessionId, BotConfiguration, u64, Reply<BotView>),
    Enable(SessionId, bool, Reply<BotView>),
    Delete(SessionId, u64, Reply<()>),
    Channels(Reply<Vec<ChannelConfiguration>>),
    Channel(String, Reply<ChannelConfiguration>),
    SaveChannel(ChannelConfiguration, Reply<()>),
    DeleteChannel(String, Reply<()>),
    Receive(String, ChannelInput, Reply<ChannelReceipt>),
    Deliveries(Option<SessionId>, Reply<Vec<ChannelDelivery>>),
    DeliveryPage(SessionId, DeliveryQuery, Reply<DeliveryPage>),
    Claim(Reply<Option<(ChannelDelivery, ChannelConfiguration)>>),
    Finish(String, DeliveryOutcome, Reply<ChannelDelivery>),
    Retry(String, bool, Reply<ChannelDelivery>),
    Resources(ProjectId, Reply<std::path::PathBuf>),
    Cursor(String, Reply<Option<String>>),
    SetCursor(String, Option<String>, String, Reply<()>),
}
impl BotCommand {
    pub(crate) fn reject(self) {
        macro_rules! reject {
            ($r:expr) => {
                let _ = $r.send(Err(AppError::StorageUnavailable.into()));
            };
        }
        match self {
            Self::List(r) => {
                reject!(r);
            }
            Self::Get(_, r)
            | Self::Create(_, r)
            | Self::Update(_, _, _, r)
            | Self::Enable(_, _, r) => {
                reject!(r);
            }
            Self::Channels(r) => {
                reject!(r);
            }
            Self::Channel(_, r) => {
                reject!(r);
            }
            Self::Delete(_, _, r)
            | Self::SaveChannel(_, r)
            | Self::DeleteChannel(_, r)
            | Self::SetCursor(_, _, _, r) => {
                reject!(r);
            }
            Self::Cursor(_, r) => {
                reject!(r);
            }
            Self::Receive(_, _, r) => {
                reject!(r);
            }
            Self::Deliveries(_, r) => {
                reject!(r);
            }
            Self::DeliveryPage(_, _, r) => {
                reject!(r);
            }
            Self::Claim(r) => {
                reject!(r);
            }
            Self::Finish(_, _, r) | Self::Retry(_, _, r) => {
                reject!(r);
            }
            Self::Resources(_, r) => {
                reject!(r);
            }
        }
    }
    pub(crate) async fn handle(self, rt: &mut Runtime) -> Result<()> {
        match self {
            Self::List(reply) => {
                let result = async {
                    let mut result = Vec::new();
                    for (session, enabled) in rt.store.bots().await? {
                        result.push(BotView {
                            session: rt.view(session.id).await?,
                            enabled,
                            model_override: rt.store.bot_model_override(session.id).await?,
                        });
                    }
                    Ok(result)
                }
                .await;
                let _ = reply.send(result);
            }
            Self::Get(id, reply) => {
                let _ = reply.send(rt.bot_view(id).await);
            }
            Self::Create(create, reply) => {
                let result = rt.create_bot(create).await;
                let _ = reply.send(result);
            }
            Self::Update(id, config, revision, reply) => {
                let result = rt.update_bot(id, config, revision).await;
                let _ = reply.send(result);
            }
            Self::Enable(id, enabled, reply) => {
                let result = async {
                    rt.store.bot(id).await?;
                    if enabled {
                        rt.resume(id).await?;
                    } else {
                        rt.pause_session(id).await?;
                        rt.stop_scope(id, None);
                    }
                    rt.publish_session(id).await?;
                    rt.bot_view(id).await
                }
                .await;
                let _ = reply.send(result);
            }
            Self::Delete(id, revision, reply) => match rt.store.bot(id).await {
                Ok(_) => rt.delete_session(id, revision, DeleteReply(reply)).await,
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Self::Channels(r) => {
                let _ = r.send(rt.store.channels(None).await);
            }
            Self::Channel(id, r) => {
                let _ = r.send(rt.store.channel(id).await);
            }
            Self::SaveChannel(c, r) => {
                let _ = r.send(rt.store.save_channel(c).await);
            }
            Self::DeleteChannel(id, r) => {
                let _ = r.send(rt.store.delete_channel(id).await);
            }
            Self::Receive(id, input, r) => {
                let result = async {
                    let (message, fresh) = rt.store.receive_channel(id, input).await?;
                    let session = rt.store.session(message.session_id).await?;
                    if fresh {
                        rt.wake_bot(&session).await?;
                        rt.publish(
                            Change::MessageBaseline {
                                range_id: uuid::Uuid::new_v4().to_string(),
                                message: std::sync::Arc::new(crate::MessageView::new(&message)),
                            },
                            Some(&session),
                        );
                        rt.publish_session(session.id).await?;
                    }
                    Ok(ChannelReceipt {
                        message_id: message.id,
                        fresh,
                    })
                }
                .await;
                let _ = r.send(result);
            }
            Self::Deliveries(id, r) => {
                let _ = r.send(rt.store.list_deliveries(id).await);
            }
            Self::DeliveryPage(id, query, r) => {
                let _ = r.send(rt.store.delivery_page(id, query).await);
            }
            Self::Claim(r) => {
                let _ = r.send(rt.store.claim_delivery().await);
            }
            Self::Finish(id, outcome, r) => {
                let _ = r.send(rt.store.finish_delivery(id, outcome).await);
            }
            Self::Retry(id, unknown, r) => {
                let _ = r.send(if unknown {
                    rt.store.retry_unknown_delivery(id).await
                } else {
                    rt.store.retry_delivery(id).await
                });
            }
            Self::Resources(id, r) => {
                let _ = r.send(rt.store.project(id).await.map(|project| project.directory));
            }
            Self::Cursor(id, r) => {
                let _ = r.send(rt.store.account_cursor(id).await);
            }
            Self::SetCursor(id, expected, next, r) => {
                let _ = r.send(rt.store.set_account_cursor(id, expected, next).await);
            }
        }
        Ok(())
    }
}
fn command(c: BotCommand) -> Command {
    Command::Bot(Box::new(c))
}
fn weight(value: &impl Serialize) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|v| v.len())
        .map_err(|e| AshError::Config(e.into()))
}
impl App {
    pub async fn account_cursor(&self, id: String) -> Result<Option<String>> {
        self.call(false, id.len(), |r| command(BotCommand::Cursor(id, r)))
            .await
    }
    pub async fn set_account_cursor(
        &self,
        id: String,
        expected: Option<String>,
        next: String,
    ) -> Result<()> {
        self.call(
            false,
            id.len() + expected.as_ref().map_or(0, String::len) + next.len(),
            |r| command(BotCommand::SetCursor(id, expected, next, r)),
        )
        .await
    }
    pub async fn bots(&self) -> Result<Vec<BotView>> {
        self.call(false, 0, |r| command(BotCommand::List(r))).await
    }
    pub async fn bot(&self, id: SessionId) -> Result<BotView> {
        self.call(false, 0, |r| command(BotCommand::Get(id, r)))
            .await
    }
    pub async fn create_bot(&self, value: CreateBot) -> Result<BotView> {
        self.call(false, weight(&value)?, |r| {
            command(BotCommand::Create(value, r))
        })
        .await
    }
    pub async fn update_bot(
        &self,
        id: SessionId,
        config: BotConfiguration,
        expected_revision: u64,
    ) -> Result<BotView> {
        self.call(false, weight(&config)?, |r| {
            command(BotCommand::Update(id, config, expected_revision, r))
        })
        .await
    }
    pub async fn set_bot_enabled(&self, id: SessionId, enabled: bool) -> Result<BotView> {
        self.call(true, 0, |r| command(BotCommand::Enable(id, enabled, r)))
            .await
    }
    /// Stop and permanently delete a registered Bot and its child agents.
    pub async fn delete_bot(&self, id: SessionId, expected_revision: u64) -> Result<()> {
        self.call(true, 0, |r| {
            command(BotCommand::Delete(id, expected_revision, r))
        })
        .await
    }
    pub async fn channels(&self) -> Result<Vec<ChannelConfiguration>> {
        self.call(false, 0, |r| command(BotCommand::Channels(r)))
            .await
    }
    pub async fn channel(&self, id: String) -> Result<ChannelConfiguration> {
        self.call(false, id.len(), |r| command(BotCommand::Channel(id, r)))
            .await
    }
    pub async fn save_channel(&self, c: ChannelConfiguration) -> Result<()> {
        self.call(false, weight(&c)?, |r| {
            command(BotCommand::SaveChannel(c, r))
        })
        .await
    }
    pub async fn delete_channel(&self, id: String) -> Result<()> {
        self.call(false, id.len(), |r| {
            command(BotCommand::DeleteChannel(id, r))
        })
        .await
    }
    pub async fn receive_channel(&self, id: String, input: ChannelInput) -> Result<ChannelReceipt> {
        self.call(false, weight(&input)? + id.len(), |r| {
            command(BotCommand::Receive(id, input, r))
        })
        .await
    }
    pub async fn deliveries(&self, bot: Option<SessionId>) -> Result<Vec<ChannelDelivery>> {
        self.call(false, 0, |r| command(BotCommand::Deliveries(bot, r)))
            .await
    }
    pub async fn delivery_page(
        &self,
        bot: SessionId,
        query: DeliveryQuery,
    ) -> Result<DeliveryPage> {
        self.call(false, 0, |r| {
            command(BotCommand::DeliveryPage(bot, query, r))
        })
        .await
    }
    pub async fn claim_delivery(&self) -> Result<Option<(ChannelDelivery, ChannelConfiguration)>> {
        self.call(false, 0, |r| command(BotCommand::Claim(r))).await
    }
    pub async fn finish_delivery(
        &self,
        id: String,
        outcome: DeliveryOutcome,
    ) -> Result<ChannelDelivery> {
        let outcome = outcome.bounded();
        self.call(false, id.len() + weight(&outcome)?, |r| {
            command(BotCommand::Finish(id, outcome, r))
        })
        .await
    }
    pub async fn retry_delivery(&self, id: String) -> Result<ChannelDelivery> {
        self.call(false, id.len(), |r| {
            command(BotCommand::Retry(id, false, r))
        })
        .await
    }
    /// Explicitly retry an ambiguous send. The operator accepts possible duplication.
    pub async fn retry_unknown_delivery(&self, id: String) -> Result<ChannelDelivery> {
        self.call(false, id.len(), |r| command(BotCommand::Retry(id, true, r)))
            .await
    }
    pub async fn bot_resources(&self, id: ProjectId) -> Result<BotResources> {
        let directory = self
            .call(false, 0, |r| command(BotCommand::Resources(id, r)))
            .await?;
        discover_resources(directory, self.data_directory().join("extensions.json")).await
    }
}
impl Runtime {
    async fn bot_view(&self, id: SessionId) -> Result<BotView> {
        let (_, enabled) = self.store.bot(id).await?;
        Ok(BotView {
            session: self.view(id).await?,
            enabled,
            model_override: self.store.bot_model_override(id).await?,
        })
    }
    async fn create_bot(&mut self, mut value: CreateBot) -> Result<BotView> {
        value.config = validate_config(value.config)?;
        if let Some(request) = self.store.bot_creation(value.id).await? {
            if request != value {
                return Err(AppError::Conflict.into());
            }
            return self.bot_view(value.id).await;
        }
        let mut session = self
            .new_session(
                value.id,
                value.project_id,
                None,
                "root".into(),
                Some("bot".into()),
                value.config.model.clone(),
            )
            .await?;
        session.title = Some(value.config.name.clone());
        session.config.profile = Some(value.config.profile.clone());
        let id = value.id;
        self.store
            .create_bot(session, value.config.enabled, value)
            .await?;
        self.publish_session(id).await?;
        self.bot_view(id).await
    }
    async fn update_bot(
        &mut self,
        id: SessionId,
        config: BotConfiguration,
        revision: u64,
    ) -> Result<BotView> {
        let config = validate_config(config)?;
        let (mut session, was_enabled) = self.store.bot(id).await?;
        if self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        session.title = Some(config.name);
        session.config.profile = Some(config.profile);
        let model = config
            .model
            .clone()
            .unwrap_or_else(|| self.selected.clone());
        self.models
            .context_window(&model)
            .map_err(|e| AshError::Config(e.into()))?;
        session.config.model = ash_core::ModelId::new(model);
        self.store
            .update_bot(session, config.enabled, revision, config.model)
            .await?;
        if !config.enabled {
            self.pause_session(id).await?;
            self.stop_scope(id, None);
        } else if !was_enabled {
            self.resume(id).await?;
        }
        self.publish_session(id).await?;
        self.bot_view(id).await
    }
}
async fn discover_resources(
    directory: std::path::PathBuf,
    path: std::path::PathBuf,
) -> Result<BotResources> {
    tokio::task::spawn_blocking(move || {
        let extensions = crate::settings::read_extensions(&path)?;
        let skills = ash_agent::Skill::discover(&directory)?
            .into_iter()
            .filter(|s| !extensions.disabled_skills.contains(&s.name))
            .map(|s| ash_core::SkillEntry {
                name: s.name,
                description: s.description,
                tools: s.tools.unwrap_or_default(),
            })
            .collect();
        let mcp_servers = extensions
            .mcp_servers
            .into_iter()
            .map(|s| BotMcpResource {
                name: s.config.name,
                enabled: s.enabled,
            })
            .collect();
        let mut tools = ash_tools::tools(directory)?
            .into_iter()
            .map(|t| t.name().to_owned())
            .collect::<Vec<_>>();
        tools.extend(
            [
                "spawn_agent",
                "followup_task",
                "send_message",
                "list_agents",
                "wait_agent",
                "interrupt_agent",
                "bot_reply",
            ]
            .map(String::from),
        );
        Ok(BotResources {
            skills,
            mcp_servers,
            tools,
        })
    })
    .await
    .map_err(|e| AshError::Config(e.into()))?
}
fn validate_config(mut config: BotConfiguration) -> Result<BotConfiguration> {
    if config.name.trim().is_empty() || config.name.len() > 200 {
        return Err(AshError::Config("Bot name must contain 1–200 bytes".into()));
    }
    config.profile = config.profile.validate_configuration()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_details_are_bounded_at_utf8_boundaries() {
        let outcome = DeliveryOutcome::failed("错".repeat(4000));
        let error = outcome.error().unwrap();
        assert!(error.len() <= 8 * 1024);
        assert_eq!(error.chars().last(), Some('错'));
        assert_eq!(outcome.state(), DeliveryState::Failed);
        assert_eq!(outcome.receipt(), None);
    }

    #[test]
    fn platform_reply_capabilities_are_not_exposed_to_models_or_browsers() {
        let delivery = ChannelDelivery {
            id: "delivery".into(),
            channel_id: "channel".into(),
            input_id: MessageId::new(),
            external_id: "external".into(),
            conversation: "conversation".into(),
            reply_context: Some("private-platform-context-token".into()),
            sequence: 1,
            text: "reply".into(),
            state: DeliveryState::Pending,
            attempts: 0,
            receipt: None,
            error: None,
        };
        let json = serde_json::to_value(delivery).unwrap();
        assert!(json.get("reply_context").is_none());
        assert!(!json.to_string().contains("private-platform-context-token"));
    }
}
