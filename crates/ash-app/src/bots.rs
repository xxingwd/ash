use crate::{Project, SessionView};
use ash_agent::Profile;
use ash_core::{Input, ItemId, ProjectId, SessionId};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize)]
pub struct BotView {
    pub session: SessionView,
    pub configuration: BotConfiguration,
    pub workspace: Project,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<BotThreadView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BotThreadView {
    pub session_id: SessionId,
    pub channel_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_received_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotConfiguration {
    pub name: String,
    pub model: Option<String>,
    pub profile: BotProfile,
    pub allowed_projects: Vec<ProjectId>,
    pub enabled: bool,
}

#[cfg(test)]
#[test]
fn bot_configuration_requires_explicit_enabled() {
    let mut value = serde_json::json!({
        "name": "bot", "model": null,
        "profile": {"description": "d", "instructions": "i", "tools": [], "skills": [], "mcp_servers": []},
        "allowed_projects": []
    });
    assert!(serde_json::from_value::<BotConfiguration>(value.clone()).is_err());
    value["enabled"] = serde_json::json!(false);
    assert!(
        !serde_json::from_value::<BotConfiguration>(value)
            .unwrap()
            .enabled
    );
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotProfile {
    pub description: String,
    pub instructions: String,
    pub tools: Vec<String>,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
}

impl BotProfile {
    pub fn builtin() -> Result<Self> {
        Self::from_agent(&Profile::builtin("bot")?)
    }

    fn from_agent(profile: &Profile) -> Result<Self> {
        let (Some(tools), Some(skills), Some(mcp_servers)) =
            (profile.tools(), profile.skills(), profile.mcp_servers())
        else {
            return Err(AshError::Config(
                "Bot Profile 必须显式设置工具、Skills 和 MCP 列表".into(),
            ));
        };
        Ok(Self {
            description: profile.description().to_owned(),
            instructions: profile.instructions().to_owned(),
            tools: tools.to_vec(),
            skills: skills.to_vec(),
            mcp_servers: mcp_servers.to_vec(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChannelTransport {
    Local,
    Feishu { app_id: String },
    Qq { app_id: String },
    Weixin { bot_id: String },
}

/// The platform side of a channel with a credential account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelPlatform {
    Feishu,
    Qq,
    Weixin,
}

impl ChannelTransport {
    pub fn is_private_conversation(&self, conversation: &str, sender: &str) -> bool {
        !sender.is_empty()
            && match self {
                Self::Qq { .. } => conversation.strip_prefix("c2c:") == Some(sender),
                Self::Feishu { .. } => conversation.strip_prefix("p2p:") == Some(sender),
                Self::Weixin { .. } => conversation == sender,
                Self::Local => false,
            }
    }

    /// Stable platform account identity; credential rotation does not reset its cursor.
    pub fn account_id(&self) -> Option<String> {
        self.platform_account().map(|(_, account)| account)
    }

    pub fn platform_account(&self) -> Option<(ChannelPlatform, String)> {
        match self {
            Self::Feishu { app_id } => Some((ChannelPlatform::Feishu, format!("feishu:{app_id}"))),
            Self::Qq { app_id } => Some((ChannelPlatform::Qq, format!("qq:{app_id}"))),
            Self::Weixin { bot_id } => Some((ChannelPlatform::Weixin, format!("weixin:{bot_id}"))),
            Self::Local => None,
        }
    }
}

#[cfg(test)]
#[test]
fn channel_transport_rejects_legacy_credential_fields() {
    for payload in [
        r#"{"kind":"feishu","app_id":"fixture","app_secret_env":"OLD_SECRET"}"#,
        r#"{"kind":"qq","app_id":"fixture","app_secret_env":""}"#,
        r#"{"kind":"weixin","bot_id":"fixture","bot_token_env":"OLD_TOKEN"}"#,
    ] {
        let error = serde_json::from_str::<ChannelTransport>(payload).unwrap_err();
        assert!(error.to_string().contains("unknown field"), "{error}");
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BotAutoAccount {
    pub bot_id: SessionId,
    pub transport: ChannelTransport,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfiguration {
    pub id: String,
    pub name: String,
    pub bot_id: SessionId,
    pub transport: ChannelTransport,
    pub conversation: String,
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

pub(crate) struct AccountInput {
    pub account: BotAutoAccount,
    pub credential_version: Option<String>,
    pub input: ChannelInput,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelReceipt {
    pub input_item_id: ItemId,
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
    pub input_id: ItemId,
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
    pub config: BotConfiguration,
}

use crate::{storage::Result, App};
use ash_core::{AppError, AshError};

#[derive(Debug, Clone, Serialize)]
pub struct BotResources {
    pub default_profile: BotProfile,
    pub skills: Vec<ash_core::SkillEntry>,
    pub mcp_servers: Vec<BotMcpResource>,
    pub tools: Vec<String>,
}
#[derive(Debug, Clone, Serialize)]
pub struct BotMcpResource {
    pub name: String,
    pub enabled: bool,
}

pub(crate) enum BotMutation {
    Configure {
        config: Box<BotConfiguration>,
        revision: u64,
    },
    Enable(bool),
}

fn weight(value: &impl Serialize) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|v| v.len())
        .map_err(|e| AshError::Config(e.into()))
}
impl App {
    pub async fn account_cursor(&self, id: String) -> Result<Option<String>> {
        self.ensure_open()?;
        let _permit = self.write_budget(id.len())?;
        self.store.account_cursor(id).await
    }
    pub async fn set_account_cursor(
        &self,
        id: String,
        expected: Option<String>,
        next: String,
    ) -> Result<()> {
        let bytes = id.len() + expected.as_ref().map_or(0, String::len) + next.len();
        self.bot_write(bytes, move |store| async move {
            store.set_account_cursor(id, expected, next).await
        })
        .await
    }
    pub async fn bots(&self) -> Result<Vec<BotView>> {
        self.ensure_open()?;
        self.store.read_bot_views().await
    }
    pub async fn bot(&self, id: SessionId) -> Result<BotView> {
        self.ensure_open()?;
        self.store.read_bot_view(id, false).await
    }
    pub async fn create_bot(&self, mut value: CreateBot) -> Result<BotView> {
        self.ensure_open()?;
        value.config = validate_config(value.config)?;
        let permit = self.write_budget(weight(&value)?)?;
        let directory = if self
            .store
            .bot_needs_workspace(value.clone(), self.catalog.clone())
            .await?
        {
            let data = self.data_directory().to_path_buf();
            let id = value.id;
            Some(
                tokio::task::spawn_blocking(move || {
                    let directory = std::fs::canonicalize(data)?
                        .join("bots")
                        .join(id.to_string())
                        .join("workspace");
                    std::fs::create_dir_all(&directory)?;
                    let resolved = crate::project::canonical_working_dir(directory.clone())
                        .map_err(|error| AshError::Config(error.into()))?;
                    if resolved != directory {
                        return Err(AshError::Config(
                            "a Bot-owned workspace cannot redirect through symlinks".into(),
                        ));
                    }
                    Ok(resolved)
                })
                .await
                .map_err(|error| AshError::Config(error.into()))??,
            )
        } else {
            None
        };
        self.store
            .accept_bot_creation(value, directory, self.catalog.clone(), permit)
            .await
    }
    pub async fn update_bot(
        &self,
        id: SessionId,
        config: BotConfiguration,
        expected_revision: u64,
    ) -> Result<BotView> {
        self.ensure_open()?;
        let config = validate_config(config)?;
        let permit = self.write_budget(weight(&config)?)?;
        self.store
            .mutate_bot(
                id,
                BotMutation::Configure {
                    config: Box::new(config),
                    revision: expected_revision,
                },
                self.catalog.clone(),
                permit,
            )
            .await
    }
    /// Persist enablement and dispatch changes without waiting for active tasks to retire.
    pub async fn set_bot_enabled(&self, id: SessionId, enabled: bool) -> Result<BotView> {
        self.ensure_open()?;
        self.store
            .mutate_bot(id, BotMutation::Enable(enabled), self.catalog.clone(), None)
            .await
    }
    /// Stop and permanently delete a registered Bot and its child agents.
    pub async fn delete_bot(&self, id: SessionId, expected_revision: u64) -> Result<()> {
        self.ensure_open()?;
        self.store.request_delete(id, expected_revision, true).await
    }
    pub async fn channels(&self) -> Result<Vec<ChannelConfiguration>> {
        self.ensure_open()?;
        self.store.native_channels().await
    }
    /// Host-only access for native channel authentication and replies.
    pub async fn bot_for_thread(&self, id: SessionId) -> Result<BotView> {
        self.ensure_open()?;
        self.store.read_bot_view(id, true).await
    }
    pub async fn bot_auto_accounts(&self) -> Result<Vec<BotAutoAccount>> {
        self.ensure_open()?;
        self.store.bot_auto_accounts().await
    }
    pub async fn save_bot_auto_account(
        &self,
        account: BotAutoAccount,
        credential: Option<SecretString>,
    ) -> Result<BotAutoAccount> {
        let bytes = weight(&account)?
            + credential
                .as_ref()
                .map_or(0, |secret| secret.expose_secret().len());
        self.bot_write(bytes, move |store| async move {
            store.save_bot_auto_account(account, credential).await
        })
        .await
    }
    /// Store a verified iLink login without changing the owning Bot.
    pub async fn save_weixin_login(
        &self,
        bot: SessionId,
        ilink_bot_id: String,
        token: SecretString,
    ) -> Result<BotAutoAccount> {
        let bytes = ilink_bot_id.len() + token.expose_secret().len();
        self.bot_write(bytes, move |store| async move {
            store.save_weixin_login(bot, ilink_bot_id, token).await
        })
        .await
    }
    pub async fn delete_bot_auto_account(&self, bot: SessionId, account: String) -> Result<()> {
        self.bot_write(account.len(), move |store| async move {
            store.delete_bot_auto_account(bot, account).await
        })
        .await
    }
    /// Accept a verified native event on a currently configured private route.
    pub async fn receive_from_account(
        &self,
        account: BotAutoAccount,
        credential_version: Option<String>,
        input: ChannelInput,
        name: String,
    ) -> Result<Option<ChannelReceipt>> {
        let bytes = weight(&input)?
            + weight(&account)?
            + name.len()
            + credential_version.as_ref().map_or(0, String::len);
        self.ensure_open()?;
        let permit = self.write_budget(bytes)?;
        self.store
            .accept_account_input(
                AccountInput {
                    account,
                    credential_version,
                    input,
                    name,
                },
                self.catalog.clone(),
                permit,
            )
            .await
            .map(|accepted| {
                accepted.map(|(item, fresh)| ChannelReceipt {
                    input_item_id: item.id,
                    fresh,
                })
            })
    }
    pub async fn channel_credential(&self, account: String) -> Result<Option<SecretString>> {
        self.ensure_open()?;
        let _permit = self.write_budget(account.len())?;
        self.store.channel_credential(account).await
    }
    pub async fn channel_credential_versions(&self) -> Result<BTreeMap<String, String>> {
        self.ensure_open()?;
        self.store.channel_credential_versions().await
    }
    pub async fn deliveries(&self, bot: Option<SessionId>) -> Result<Vec<ChannelDelivery>> {
        self.ensure_open()?;
        self.store.list_deliveries(bot).await
    }
    pub async fn delivery_page(
        &self,
        bot: SessionId,
        query: DeliveryQuery,
    ) -> Result<DeliveryPage> {
        self.ensure_open()?;
        self.store.delivery_page(bot, query).await
    }
    pub async fn claim_delivery(&self) -> Result<Option<(ChannelDelivery, ChannelConfiguration)>> {
        self.bot_write(0, |store| async move { store.claim_delivery().await })
            .await
    }
    pub async fn finish_delivery(
        &self,
        id: String,
        outcome: DeliveryOutcome,
    ) -> Result<ChannelDelivery> {
        let outcome = outcome.bounded();
        let bytes = id.len() + weight(&outcome)?;
        self.bot_write(bytes, move |store| async move {
            store.finish_delivery(id, outcome).await
        })
        .await
    }
    pub async fn retry_delivery(&self, id: String) -> Result<ChannelDelivery> {
        self.bot_write(id.len(), move |store| async move {
            store.retry_delivery(id).await
        })
        .await
    }
    /// Explicitly retry an ambiguous send. The operator accepts possible duplication.
    pub async fn retry_unknown_delivery(&self, id: String) -> Result<ChannelDelivery> {
        self.bot_write(id.len(), move |store| async move {
            store.retry_unknown_delivery(id).await
        })
        .await
    }
    async fn bot_write<T, F>(
        &self,
        bytes: usize,
        work: impl FnOnce(crate::storage::Store) -> F + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.ensure_open()?;
        let permit = self.write_budget(bytes)?;
        let store = self.store.clone();
        let (reply, result) = tokio::sync::oneshot::channel();
        self.executor.spawn(async move {
            let _permit = permit;
            let _ = reply.send(work(store).await);
        });
        result.await.map_err(|_| AppError::OutcomeUnknown)?
    }
    /// Preview resources in a registered workspace, or globals/data-directory inputs
    /// before a new Bot exists. None does not create or predict a Bot workspace.
    pub async fn bot_resources(&self, id: Option<ProjectId>) -> Result<BotResources> {
        let directory = match id {
            Some(id) => {
                self.ensure_open()?;
                self.store.bot_resource_directory(id).await?
            }
            None => self.data_directory().to_path_buf(),
        };
        discover_resources(directory, self.data_directory().join("extensions.json")).await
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
        tools.extend(crate::collaboration::TOOL_NAMES.map(String::from));
        Ok(BotResources {
            default_profile: BotProfile::builtin()?,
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
    let mut seen = std::collections::HashSet::new();
    if config.allowed_projects.iter().any(|id| !seen.insert(*id)) {
        return Err(AshError::Config("duplicate allowed project".into()));
    }
    config.allowed_projects.sort_by_key(ToString::to_string);
    config.name = config.name.trim().to_owned();
    config.profile = BotProfile::builtin()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_profile_requires_explicit_capability_lists() {
        let profile = Profile::parse(
            "bot",
            "---\ndescription: Bot\ntools: read\nskills: []\n---\nInstructions",
        )
        .unwrap();
        assert!(BotProfile::from_agent(&profile).is_err());
    }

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
            input_id: ItemId::new(),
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
