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
    #[serde(default = "bot_enabled_by_default")]
    pub enabled: bool,
}

fn bot_enabled_by_default() -> bool {
    true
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
        match self {
            Self::Feishu { app_id } => Some(format!("feishu:{app_id}")),
            Self::Qq { app_id } => Some(format!("qq:{app_id}")),
            Self::Weixin { bot_id } => Some(format!("weixin:{bot_id}")),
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

use crate::{
    runtime::{Command, DeleteReply, Reply, Runtime},
    storage::Result,
    App, Change,
};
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

pub(crate) enum BotCommand {
    List(Reply<Vec<BotView>>),
    Get(SessionId, Reply<BotView>),
    Owner(SessionId, Reply<BotView>),
    PrepareCreate(CreateBot, Reply<Option<BotView>>),
    Create(CreateBot, std::path::PathBuf, Reply<BotView>),
    Update(SessionId, BotConfiguration, u64, Reply<BotView>),
    Enable(SessionId, bool, Reply<BotView>),
    Delete(SessionId, u64, Reply<()>),
    Channels(Reply<Vec<ChannelConfiguration>>),
    AutoAccounts(Reply<Vec<BotAutoAccount>>),
    SaveAutoAccount(BotAutoAccount, Option<SecretString>, Reply<BotAutoAccount>),
    SaveWeixinLogin(SessionId, String, SecretString, Reply<BotAutoAccount>),
    DeleteAutoAccount(SessionId, String, Reply<()>),
    ReceiveAccount(
        BotAutoAccount,
        Option<String>,
        ChannelInput,
        String,
        Reply<Option<ChannelReceipt>>,
    ),
    #[cfg(test)]
    Channel(String, Reply<ChannelConfiguration>),
    #[cfg(test)]
    SaveChannel(ChannelConfiguration, Option<SecretString>, Reply<()>),
    ChannelCredential(String, Reply<Option<SecretString>>),
    ChannelCredentialVersions(Reply<BTreeMap<String, String>>),
    #[cfg(test)]
    DeleteChannel(String, Reply<()>),
    #[cfg(test)]
    Receive(
        String,
        Option<Box<ChannelConfiguration>>,
        ChannelInput,
        Reply<ChannelReceipt>,
    ),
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
    pub(crate) async fn handle(self, rt: &mut Runtime) -> Result<()> {
        match self {
            Self::List(reply) => {
                let result = async {
                    let mut result = Vec::new();
                    for (session, _) in rt.store.bots().await? {
                        result.push(rt.bot_view(session.id).await?);
                    }
                    Ok(result)
                }
                .await;
                let _ = reply.send(result);
            }
            Self::Get(id, reply) => {
                let _ = reply.send(rt.bot_view(id).await);
            }
            Self::Owner(thread, reply) => {
                let result = async {
                    let owner = rt
                        .store
                        .bot_thread_owner(thread)
                        .await?
                        .ok_or(AppError::NotFound)?;
                    rt.bot_view(owner).await
                }
                .await;
                let _ = reply.send(result);
            }
            Self::PrepareCreate(create, reply) => {
                let _ = reply.send(rt.prepare_bot_creation(create).await);
            }
            Self::Create(create, directory, reply) => {
                let result = rt.create_bot(create, directory).await;
                let _ = reply.send(result);
            }
            Self::Update(id, config, revision, reply) => {
                let result = rt.update_bot(id, config, revision).await;
                let _ = reply.send(result);
            }
            Self::Enable(id, enabled, reply) => {
                let result = async {
                    rt.bot_view(id).await?;
                    if enabled {
                        rt.resume(id).await?;
                    } else {
                        rt.pause_session(id).await?;
                        rt.stop_scope(id, None);
                    }
                    rt.apply_bot_threads_enabled(id, enabled).await?;
                    rt.publish_session(id).await?;
                    rt.bot_view(id).await
                }
                .await;
                let _ = reply.send(result);
            }
            Self::Delete(id, revision, reply) => match rt.bot_view(id).await {
                Ok(_) => rt.delete_session(id, revision, DeleteReply(reply)).await,
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Self::Channels(r) => {
                let _ = r.send(rt.store.native_channels().await);
            }
            Self::AutoAccounts(r) => {
                let _ = r.send(rt.store.bot_auto_accounts().await);
            }
            Self::SaveAutoAccount(account, credential, r) => {
                let result = async {
                    let owner = rt.store.session(account.bot_id).await?;
                    if rt.is_stopping(&owner) {
                        return Err(AppError::Busy.into());
                    }
                    rt.store.save_bot_auto_account(account, credential).await
                }
                .await;
                let _ = r.send(result);
            }
            Self::SaveWeixinLogin(bot, id, token, r) => {
                let result = async {
                    let owner = rt.store.session(bot).await?;
                    if rt.is_stopping(&owner) {
                        return Err(AppError::Busy.into());
                    }
                    rt.store.save_weixin_login(bot, id, token).await
                }
                .await;
                let _ = r.send(result);
            }
            Self::DeleteAutoAccount(bot, account, r) => {
                let _ = r.send(rt.store.delete_bot_auto_account(bot, account).await);
            }
            Self::ReceiveAccount(account, version, input, name, r) => {
                let _ = r.send(rt.receive_from_account(account, version, input, name).await);
            }
            #[cfg(test)]
            Self::Channel(id, r) => {
                let _ = r.send(rt.store.channel(id).await);
            }
            #[cfg(test)]
            Self::SaveChannel(c, credential, r) => {
                let _ = r.send(rt.store.save_channel_with_credential(c, credential).await);
            }
            Self::ChannelCredential(account, r) => {
                let _ = r.send(rt.store.channel_credential(account).await);
            }
            Self::ChannelCredentialVersions(r) => {
                let _ = r.send(rt.store.channel_credential_versions().await);
            }
            #[cfg(test)]
            Self::DeleteChannel(id, r) => {
                let _ = r.send(rt.store.delete_channel(id).await);
            }
            #[cfg(test)]
            Self::Receive(id, expected, input, r) => {
                let result = async {
                    // Reconciliation snapshots may predate a delete/recreate of
                    // the same channel id. Check identity in the serial runtime.
                    if let Some(expected) = expected {
                        let current = rt.store.channel(id.clone()).await?;
                        if current.bot_id != expected.bot_id
                            || current.transport != expected.transport
                            || current.conversation != expected.conversation
                        {
                            return Err(AppError::Forbidden.into());
                        }
                    }
                    let (message, fresh) = rt.store.receive_channel(id, input).await?;
                    rt.channel_receipt(&message, fresh).await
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
    pub async fn create_bot(&self, mut value: CreateBot) -> Result<BotView> {
        value.config = validate_config(value.config)?;
        if let Some(existing) = self
            .call(false, weight(&value)?, |r| {
                command(BotCommand::PrepareCreate(value.clone(), r))
            })
            .await?
        {
            return Ok(existing);
        }
        let data = self.data_directory().to_path_buf();
        let id = value.id;
        let directory = tokio::task::spawn_blocking(move || {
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
        .map_err(|error| AshError::Config(error.into()))??;
        self.call(false, weight(&value)?, |r| {
            command(BotCommand::Create(value, directory, r))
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
    #[cfg(test)]
    pub async fn channel(&self, id: String) -> Result<ChannelConfiguration> {
        self.call(false, id.len(), |r| command(BotCommand::Channel(id, r)))
            .await
    }
    #[cfg(test)]
    pub async fn save_channel(&self, c: ChannelConfiguration) -> Result<()> {
        self.save_channel_with_credential(c, None).await
    }
    /// Credentials never appear in the configuration returned to clients.
    #[cfg(test)]
    pub async fn save_channel_with_credential(
        &self,
        c: ChannelConfiguration,
        credential: Option<SecretString>,
    ) -> Result<()> {
        let bytes = weight(&c)?
            + credential
                .as_ref()
                .map_or(0, |value| value.expose_secret().len());
        self.call(false, bytes, |r| {
            command(BotCommand::SaveChannel(c, credential, r))
        })
        .await
    }
    /// Host-only access for native channel authentication and replies.
    pub async fn bot_for_thread(&self, id: SessionId) -> Result<BotView> {
        self.call(false, 0, |r| command(BotCommand::Owner(id, r)))
            .await
    }
    pub async fn bot_auto_accounts(&self) -> Result<Vec<BotAutoAccount>> {
        self.call(false, 0, |r| command(BotCommand::AutoAccounts(r)))
            .await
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
        self.call(false, bytes, |r| {
            command(BotCommand::SaveAutoAccount(account, credential, r))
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
        self.call(false, bytes, |r| {
            command(BotCommand::SaveWeixinLogin(bot, ilink_bot_id, token, r))
        })
        .await
    }
    pub async fn delete_bot_auto_account(&self, bot: SessionId, account: String) -> Result<()> {
        self.call(false, account.len(), |r| {
            command(BotCommand::DeleteAutoAccount(bot, account, r))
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
        self.call(false, bytes, |r| {
            command(BotCommand::ReceiveAccount(
                account,
                credential_version,
                input,
                name,
                r,
            ))
        })
        .await
    }
    pub async fn channel_credential(&self, account: String) -> Result<Option<SecretString>> {
        self.call(false, account.len(), |r| {
            command(BotCommand::ChannelCredential(account, r))
        })
        .await
    }
    pub async fn channel_credential_versions(&self) -> Result<BTreeMap<String, String>> {
        self.call(false, 0, |r| {
            command(BotCommand::ChannelCredentialVersions(r))
        })
        .await
    }
    #[cfg(test)]
    pub async fn delete_channel(&self, id: String) -> Result<()> {
        self.call(false, id.len(), |r| {
            command(BotCommand::DeleteChannel(id, r))
        })
        .await
    }
    #[cfg(test)]
    pub async fn receive_channel(&self, id: String, input: ChannelInput) -> Result<ChannelReceipt> {
        self.call(false, weight(&input)? + id.len(), |r| {
            command(BotCommand::Receive(id, None, input, r))
        })
        .await
    }
    /// Receive from a reconciled native binding without routing to a replacement
    /// that might have reused its id. Enabled state and allowlist are read live.
    #[cfg(test)]
    pub async fn receive_from_binding(
        &self,
        binding: ChannelConfiguration,
        input: ChannelInput,
    ) -> Result<ChannelReceipt> {
        let id = binding.id.clone();
        self.call(false, weight(&input)? + weight(&binding)? + id.len(), |r| {
            command(BotCommand::Receive(id, Some(Box::new(binding)), input, r))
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
    /// Preview resources in a registered workspace, or globals/data-directory inputs
    /// before a new Bot exists. None does not create or predict a Bot workspace.
    pub async fn bot_resources(&self, id: Option<ProjectId>) -> Result<BotResources> {
        let directory = match id {
            Some(id) => {
                self.call(false, 0, |r| command(BotCommand::Resources(id, r)))
                    .await?
            }
            None => self.data_directory().to_path_buf(),
        };
        discover_resources(directory, self.data_directory().join("extensions.json")).await
    }
}
impl Runtime {
    async fn bot_view(&self, id: SessionId) -> Result<BotView> {
        if self.store.bot_thread_owner(id).await?.is_some() {
            return Err(AppError::NotFound.into());
        }
        let (session, enabled) = self.store.bot(id).await?;
        Ok(BotView {
            configuration: BotConfiguration {
                name: session
                    .title
                    .clone()
                    .unwrap_or_else(|| session.name.clone()),
                model: self.store.bot_model_override(id).await?,
                profile: BotProfile::builtin()?,
                allowed_projects: self.store.bot_allowed_projects(id).await?,
                enabled,
            },
            threads: self.store.bot_threads(id).await?,
            workspace: self.store.workspace(id).await?,
            session: self.view(id).await?,
        })
    }
    async fn prepare_bot_creation(&self, mut value: CreateBot) -> Result<Option<BotView>> {
        value.config = validate_config(value.config)?;
        if let Some(mut request) = self.store.bot_creation(value.id).await? {
            request.config.profile.clone_from(&value.config.profile);
            if request != value {
                return Err(AppError::Conflict.into());
            }
            return self.bot_view(value.id).await.map(Some);
        }
        let project_id = ProjectId::from(uuid::Uuid::from(value.id));
        for occupied in [
            self.store.session(value.id).await.map(|_| ()),
            self.store.project(project_id).await.map(|_| ()),
        ] {
            match occupied {
                Ok(()) => return Err(AppError::Conflict.into()),
                Err(AshError::App(AppError::NotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        self.models
            .context_window(value.config.model.as_deref().unwrap_or(&self.selected))
            .map_err(|error| AshError::Config(error.into()))?;
        for project in &value.config.allowed_projects {
            self.store.project(*project).await?;
            if self.store.internal_workspace(*project).await? {
                return Err(AppError::Forbidden.into());
            }
        }
        Ok(None)
    }
    async fn create_bot(
        &mut self,
        value: CreateBot,
        directory: std::path::PathBuf,
    ) -> Result<BotView> {
        if let Some(existing) = self.prepare_bot_creation(value.clone()).await? {
            return Ok(existing);
        }
        let mut session = self
            .new_session(
                value.id,
                ProjectId::from(uuid::Uuid::from(value.id)),
                None,
                "root".into(),
                Some("bot".into()),
                value.config.model.clone(),
            )
            .await?;
        session.title = Some(value.config.name.clone());
        session.config.profile = Some(Profile::builtin("bot")?);
        let id = value.id;
        self.store
            .create_bot(session, value.config.enabled, value, directory)
            .await?;
        self.publish_session(id).await?;
        self.bot_view(id).await
    }
    async fn new_bot_thread(&self, owner: SessionId, name: &str) -> Result<crate::Session> {
        let (root, _) = self.store.bot(owner).await?;
        if self.is_stopping(&root) {
            return Err(AppError::Busy.into());
        }
        let id = SessionId::new();
        let mut session = self
            .new_session(
                id,
                root.project_id,
                None,
                "channel".into(),
                Some("bot".into()),
                self.store
                    .bot_model_override(owner)
                    .await?
                    .filter(|model| self.models.context_window(model).is_ok()),
            )
            .await?;
        session.title = Some(name.to_owned());
        Ok(session)
    }

    async fn receive_from_account(
        &mut self,
        account: BotAutoAccount,
        version: Option<String>,
        input: ChannelInput,
        name: String,
    ) -> Result<Option<ChannelReceipt>> {
        let session = match self.new_bot_thread(account.bot_id, &name).await {
            Err(AshError::App(AppError::NotFound)) => return Ok(None),
            result => result?,
        };
        let Some((message, fresh)) = self
            .store
            .receive_from_account(account, version, session, name, input)
            .await?
        else {
            return Ok(None);
        };
        self.channel_receipt(&message, fresh).await.map(Some)
    }

    async fn channel_receipt(
        &mut self,
        message: &ash_core::Item,
        fresh: bool,
    ) -> Result<ChannelReceipt> {
        let session = self.store.session(message.session_id).await?;
        if fresh {
            self.request_progression(&session, crate::progression::InputCause::Channel)
                .await?;
            let mut budget = crate::PAGE_BYTES;
            let item =
                crate::ItemOverview::new(message, crate::ItemDurability::Confirmed, &mut budget)
                    .ok_or(AppError::Conflict)?;
            self.publish(
                Change::ItemBaseline {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    item,
                },
                Some(&session),
            );
            self.publish_session(session.id).await?;
        }
        Ok(ChannelReceipt {
            input_item_id: message.id,
            fresh,
        })
    }

    pub(crate) async fn apply_bot_threads_enabled(
        &mut self,
        owner: SessionId,
        enabled: bool,
    ) -> Result<()> {
        for thread in self.store.bot_threads(owner).await? {
            if enabled {
                self.resume(thread.session_id).await?;
            } else {
                self.stop_scope(thread.session_id, None);
            }
            self.publish_session(thread.session_id).await?;
        }
        Ok(())
    }
    async fn update_bot(
        &mut self,
        id: SessionId,
        config: BotConfiguration,
        revision: u64,
    ) -> Result<BotView> {
        if self.store.bot_thread_owner(id).await?.is_some() {
            return Err(AppError::NotFound.into());
        }
        let config = validate_config(config)?;
        let (mut session, was_enabled) = self.store.bot(id).await?;
        if self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        session.title = Some(config.name.clone());
        session.config.profile = Some(Profile::builtin("bot")?);
        let model = config
            .model
            .clone()
            .unwrap_or_else(|| self.selected.clone());
        self.models
            .context_window(&model)
            .map_err(|e| AshError::Config(e.into()))?;
        session.config.model = ash_core::ModelId::new(model);
        self.store
            .update_bot(
                session,
                config.enabled,
                revision,
                config.model,
                config.allowed_projects,
            )
            .await?;
        if !config.enabled {
            self.pause_session(id).await?;
            self.stop_scope(id, None);
        } else if !was_enabled {
            self.resume(id).await?;
        }
        if config.enabled != was_enabled {
            self.apply_bot_threads_enabled(id, config.enabled).await?;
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
