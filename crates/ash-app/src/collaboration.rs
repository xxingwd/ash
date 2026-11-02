use crate::{
    app::request,
    runtime::{Command, Queued, Reply, Runtime},
    storage::Result,
    Session,
};
use ash_core::{
    AppError, AshError, Input, InputMode, MessageId, MessageRef, SessionId, Tool, ToolContext,
    ToolError, ToolOutput, ToolTimeout,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

pub(crate) struct Collaboration {
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    tools: Vec<Arc<dyn Tool>>,
}
impl Collaboration {
    pub fn new(sender: mpsc::WeakSender<Queued>, bytes: Arc<Semaphore>, session: &Session) -> Self {
        Self {
            tools: tools(sender.clone(), bytes.clone(), session),
            sender,
            bytes,
        }
    }
}
#[async_trait::async_trait]
impl ash_core::Extension for Collaboration {
    fn kind(&self) -> ash_core::ExtensionKind {
        ash_core::ExtensionKind::Collaboration
    }
    async fn prepare(
        &self,
        context: &ash_core::PrepareContext<'_>,
    ) -> Result<ash_core::PrepareOutput> {
        let sender = self.sender.upgrade().ok_or(AppError::StorageUnavailable)?;
        let agents = request(&sender, &self.bytes, 0, |reply| Command::AgentOverview {
            session_id: context.session_id,
            message_id: context.message_id,
            reply,
        })
        .await?;
        Ok(ash_core::PrepareOutput::Collaboration {
            agents,
            tools: matches!(context.boundary, ash_core::PrepareBoundary::Start)
                .then(|| self.tools.clone()),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ToolKind {
    Spawn,
    Send,
    Followup,
    Wait,
    List,
    Interrupt,
}
impl ToolKind {
    fn name(self) -> &'static str {
        match self {
            Self::Spawn => "spawn_agent",
            Self::Send => "send_message",
            Self::Followup => "followup_task",
            Self::Wait => "wait_agent",
            Self::List => "list_agents",
            Self::Interrupt => "interrupt_agent",
        }
    }
}
pub(crate) fn tools(
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    session: &Session,
) -> Vec<Arc<dyn Tool>> {
    [
        ToolKind::Spawn,
        ToolKind::Send,
        ToolKind::Followup,
        ToolKind::Wait,
        ToolKind::List,
        ToolKind::Interrupt,
    ]
    .into_iter()
    .filter(|kind| {
        session.parent_id.is_none()
            || matches!(kind, ToolKind::Send | ToolKind::Wait | ToolKind::List)
    })
    .map(|kind| {
        Arc::new(AgentTool {
            kind,
            sender: sender.clone(),
            bytes: bytes.clone(),
        }) as Arc<dyn Tool>
    })
    .collect()
}
#[derive(Serialize, Deserialize)]
struct DeliveryReceipt {
    agent_id: SessionId,
    message_id: MessageId,
}
impl DeliveryReceipt {
    fn output(self) -> Result<ToolOutput> {
        serde_json::to_string(&self)
            .map(Into::into)
            .map_err(|error| AshError::Config(error.to_string()))
    }
}
struct AgentTool {
    kind: ToolKind,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ProfileName {
    Default,
    Explore,
    Review,
}
impl ProfileName {
    fn name(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Explore => "explore",
            Self::Review => "review",
        }
    }
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpawnArgs {
    message: String,
    profile: Option<ProfileName>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    agent_id: SessionId,
    message: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    agent_id: SessionId,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}
fn schema<T: schemars::JsonSchema>() -> Value {
    schemars::schema_for!(T).to_value()
}
fn args<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| AshError::Config(e.to_string()))
}
fn source(context: &ToolContext) -> MessageRef {
    MessageRef {
        session_id: context.session_id,
        message_id: context.message_id,
        part_id: Some(context.part_id),
    }
}
#[async_trait::async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str {
        self.kind.name()
    }
    fn description(&self) -> &str {
        match self.kind {
        ToolKind::Spawn => "Create a persistent direct child with its first task. Returns immediately. The host forwards the child's final output automatically; use send_message for progress and questions. Only roots can spawn.",
        ToolKind::Send => "Deliver a durable passive message to your parent or direct child. An idle recipient stays idle; a running recipient receives it at its next safe boundary. Does not wait or interrupt.",
        ToolKind::Followup => "Send an active task to a direct child. Starts an idle child or supplies input at its next safe boundary. Does not interrupt current work.",
        ToolKind::Wait => "Wait for child state or incoming input, without cancelling children. Returns metadata; incoming reports follow through the inbox. Omit agent_ids to wait for current working children. After a partial result, wait only for remaining targets. timeout is seconds, default 30, maximum 300.",
        ToolKind::List => "Read current state of yourself, your parent and direct children. Does not start or consume work.",
        ToolKind::Interrupt => "Stop a direct child and wait for its active execution to end. Preserves queued input and history; use followup_task to restart deliberately.",
    }
    }
    fn instructions(&self) -> Option<&str> {
        matches!(self.kind, ToolKind::Wait).then_some(
            "Collaboration inputs arrive at safe model boundaries, separately from tool results. \
             When spawn_agent is available, spawn independent tasks, continue useful work, then \
             wait_agent for results. After a partial result, wait only for the remaining working \
             children. Do not repeatedly follow up merely to collect a result. The host forwards \
             each child execution's final output automatically; use send_message for progress or \
             questions, and avoid sending the complete final report twice. If you finish before \
             a child, its passive report waits for your next active input.",
        )
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Disabled
    }
    fn acquires_tool_permit(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        match self.kind {
            ToolKind::Spawn => schema::<SpawnArgs>(),
            ToolKind::Send | ToolKind::Followup => schema::<SendArgs>(),
            ToolKind::Wait => schema::<crate::waiting::WaitArgs>(),
            ToolKind::List => schema::<Empty>(),
            ToolKind::Interrupt => schema::<Target>(),
        }
    }
    fn preview(&self, input: &Value) -> ash_core::ToolPreview {
        let mut preview =
            ash_core::ToolPreview::text(input["message"].as_str().unwrap_or_default());
        preview.resource = input["agent_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .map(|session_id| ash_core::ToolResource::Session { session_id });
        preview.waiting_for_agent = matches!(self.kind, ToolKind::Wait | ToolKind::Interrupt);
        preview
    }
    fn finish_preview(&self, preview: &mut ash_core::ToolPreview, output: &ToolOutput) {
        if matches!(self.kind, ToolKind::Spawn) {
            if let Ok(receipt) = serde_json::from_str::<DeliveryReceipt>(&output.text) {
                preview.resource = Some(ash_core::ToolResource::Session {
                    session_id: receipt.agent_id,
                });
            }
        }
    }
    async fn execute(
        &self,
        context: ToolContext,
        value: Value,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| ToolError::Execution("host is closed".into()))?;
        let size = serde_json::to_vec(&value)
            .map_err(|e| ToolError::Execution(e.to_string()))?
            .len();
        if matches!(self.kind, ToolKind::Interrupt) {
            let target: Target = args(value).map_err(|e| ToolError::Execution(e.to_string()))?;
            request(&sender, &self.bytes, size, |reply| {
                Command::InterruptAgent {
                    context,
                    target: target.agent_id,
                    reply,
                }
            })
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
            return Ok(json!({"agent_id":target.agent_id,"interrupted":true})
                .to_string()
                .into());
        }
        request(&sender, &self.bytes, size, |reply| Command::Tool {
            context,
            kind: self.kind,
            args: value,
            reply,
        })
        .await
        .map_err(|e| ToolError::Execution(e.to_string()))
    }
}
impl Runtime {
    pub(crate) async fn agent_overview(
        &self,
        source: SessionId,
        message_id: MessageId,
    ) -> Result<Vec<ash_core::AgentSummary>> {
        let active = self.active.get(&source).ok_or(AppError::Conflict)?;
        if active.message.id != message_id {
            return Err(AppError::Conflict.into());
        }
        let sessions = self
            .store
            .sessions(None, Some(active.session.root_id))
            .await?;
        let mut summaries = Vec::new();
        for session in sessions.into_iter().filter(|session| {
            session.id == source
                || session.parent_id == Some(source)
                || active.session.parent_id == Some(session.id)
        }) {
            summaries.push(ash_core::AgentSummary {
                session_id: session.id,
                parent_id: session.parent_id,
                name: session.name,
                running: self.active.contains_key(&session.id),
                queued: self.store.queued_count(session.id).await?,
            });
        }
        Ok(summaries)
    }
    pub(crate) fn validate_context(&self, context: &ToolContext) -> Result<()> {
        let active = self
            .active
            .get(&context.session_id)
            .ok_or(AppError::Conflict)?;
        if active.message.id != context.message_id {
            return Err(AppError::Conflict.into());
        }
        if context.cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        if self.is_stopping(&active.session) {
            return Err(AppError::Busy.into());
        }
        Ok(())
    }
    pub(crate) async fn authorize_message(
        &self,
        context: &ToolContext,
        target: &Session,
    ) -> Result<()> {
        let source = self.store.session(context.session_id).await?;
        if target.parent_id == Some(source.id) || source.parent_id == Some(target.id) {
            Ok(())
        } else {
            Err(AppError::Forbidden.into())
        }
    }

    pub(crate) async fn tool(
        &mut self,
        context: ToolContext,
        kind: ToolKind,
        value: Value,
        reply: Reply<ToolOutput>,
    ) {
        if let Err(error) = self.validate_context(&context) {
            let _ = reply.send(Err(error));
            return;
        }
        if matches!(kind, ToolKind::Wait) {
            match args(value) {
                Ok(args) => self.wait_agent(context, args, reply).await,
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
            return;
        }
        let result = match kind {
            ToolKind::Spawn => self.spawn_agent(&context, value).await,
            ToolKind::Send => {
                self.deliver_agent_input(&context, value, InputMode::Passive)
                    .await
            }
            ToolKind::Followup => {
                self.deliver_agent_input(&context, value, InputMode::Active)
                    .await
            }
            ToolKind::List => self.list_agents(&context, value).await,
            ToolKind::Wait | ToolKind::Interrupt => Err(AppError::Conflict.into()),
        };
        let _ = reply.send(result);
    }
    async fn spawn_agent(&mut self, context: &ToolContext, value: Value) -> Result<ToolOutput> {
        let args: SpawnArgs = args(value)?;
        let input = Input::from(args.message.clone());
        input.validate()?;
        let caller = self.store.session(context.session_id).await?;
        if caller.parent_id.is_some() {
            return Err(AppError::Forbidden.into());
        }
        let id = SessionId::from(uuid::Uuid::from(context.part_id));
        match self.store.session(id).await {
            Ok(_) => {} // A retry does not consume another creation slot.
            Err(AshError::App(AppError::NotFound)) => {
                if self.store.sessions(None, Some(caller.root_id)).await?.len() >= 200 {
                    return Err(AppError::Overloaded.into());
                }
            }
            Err(error) => return Err(error),
        }
        let session = self
            .new_session(
                id,
                caller.project_id,
                Some(caller.id),
                args.profile.as_ref().map(|profile| profile.name().into()),
                None,
            )
            .await?;
        let input_id = MessageId::from(uuid::Uuid::from(context.part_id));
        let spec = serde_json::to_value(&args).map_err(|e| AshError::Config(e.to_string()))?;
        let (session, input, fresh) = self
            .store
            .create_agent(session, source(context), spec, (input_id, input))
            .await?;
        self.publish_agent_input(&session, input, fresh).await?;
        DeliveryReceipt {
            agent_id: id,
            message_id: input_id,
        }
        .output()
    }
    async fn deliver_agent_input(
        &mut self,
        context: &ToolContext,
        value: Value,
        mode: InputMode,
    ) -> Result<ToolOutput> {
        let args: SendArgs = args(value)?;
        let input = Input::from(args.message);
        input.validate()?;
        let session = self.store.session(args.agent_id).await?;
        self.authorize_message(context, &session).await?;
        if mode == InputMode::Active && session.parent_id != Some(context.session_id) {
            return Err(AppError::Forbidden.into());
        }
        if self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        let id = MessageId::from(uuid::Uuid::from(context.part_id));
        let (input, fresh) = self
            .store
            .send_mode(
                session.selected_branch_id,
                id,
                input,
                Some(source(context)),
                None,
                mode,
            )
            .await?;
        self.publish_agent_input(&session, input, fresh).await?;
        DeliveryReceipt {
            agent_id: session.id,
            message_id: id,
        }
        .output()
    }
    pub(crate) async fn publish_agent_input(
        &mut self,
        session: &Session,
        input: Arc<ash_core::Message>,
        fresh: bool,
    ) -> Result<()> {
        if fresh {
            if input.input_mode() == Some(InputMode::Active) {
                self.scheduler.enable(session.id);
            }
            self.publish(
                crate::Change::MessageBaseline {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    message: Arc::new(crate::MessageView::new(&input)),
                },
                Some(session),
            );
            self.publish_session(session.id).await?;
        }
        Ok(())
    }
    async fn list_agents(&self, context: &ToolContext, value: Value) -> Result<ToolOutput> {
        let _: Empty = args(value)?;
        let caller = self.store.session(context.session_id).await?;
        let mut views = Vec::new();
        for session in self.store.sessions(None, Some(caller.root_id)).await? {
            if session.id == caller.id
                || session.parent_id == Some(caller.id)
                || caller.parent_id == Some(session.id)
            {
                views.push(self.view(session.id).await?);
            }
        }
        Ok(serde_json::to_string(&views)
            .map_err(|e| AshError::Config(e.to_string()))?
            .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collaboration_arguments_reject_old_modes_empty_profiles_and_missing_tasks() {
        assert!(args::<SpawnArgs>(json!({})).is_err());
        assert!(args::<SpawnArgs>(json!({"message":"task","profile":""})).is_err());
        assert!(args::<SpawnArgs>(json!({"message":"task","reply_mode":"sync"})).is_err());
        let valid: SpawnArgs = args(json!({"message":"task"})).unwrap();
        assert!(valid.profile.is_none());
        for name in ["default", "explore", "review"] {
            assert!(args::<SpawnArgs>(json!({"message":"task","profile":name})).is_ok());
        }
        assert!(
            args::<SendArgs>(json!({"session_id":SessionId::new(), "message":"task"})).is_err()
        );
    }

    #[test]
    fn child_tools_cannot_spawn_followup_or_interrupt() {
        let (sender, _) = mpsc::channel(1);
        let mut session = crate::Session {
            id: SessionId::new(),
            project_id: ash_core::ProjectId::new(),
            parent_id: None,
            root_id: SessionId::new(),
            selected_branch_id: ash_core::BranchId::new(),
            name: "root".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            origin: None,
            created_at: String::new(),
            updated_at: String::new(),
            revision: 0,
            archived: false,
        };
        let bytes = Arc::new(Semaphore::new(1024));
        let root_tools = tools(sender.downgrade(), bytes.clone(), &session);
        assert_eq!(root_tools.len(), 6);
        assert!(root_tools
            .iter()
            .all(|tool| !tool.acquires_tool_permit() && tool.timeout() == ToolTimeout::Disabled));
        session.parent_id = Some(session.root_id);
        let child_tools = tools(sender.downgrade(), bytes, &session);
        assert_eq!(
            child_tools
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["send_message", "wait_agent", "list_agents"]
        );
    }
}
