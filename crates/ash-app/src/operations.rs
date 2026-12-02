//! Trusted, session-scoped collaboration for embedded App callers.
//!
//! A handle delegates on behalf of its owner Session; the real input reference is
//! provenance, not proof that a model requested the operation. Handles are never
//! deserialized from RPC. Mutation identities survive until the owner is deleted.
use crate::{runtime::Runtime, storage::Result, App, SessionView};
use ash_core::{
    AppError, AshError, CancellationToken, Input, InvocationRef, ItemId, ItemRef, ProjectId,
    SessionId, ToolContext, TurnRef,
};
use serde::{Deserialize, Serialize};

/// Caller-chosen identity scoped to one owner Session. Reuse only for exact retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OperationId(pub uuid::Uuid);
impl OperationId {
    /// Allocate an identity; persist it before submitting a recoverable operation.
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}
impl Default for OperationId {
    fn default() -> Self {
        Self::new()
    }
}

/// Built-in child profiles; custom environments and deeper topology are not exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentProfile {
    Default,
    Explore,
    Review,
}
impl AgentProfile {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Explore => "explore",
            Self::Review => "review",
        }
    }
}

/// A direct child's first task. Profile omission selects the built-in default profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent<I = ItemId> {
    pub name: String,
    pub input: Input,
    pub profile: Option<AgentProfile>,
    pub request_id: Option<I>,
}
/// A new task for an existing direct child; Bots must bind the original channel request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTask<I = ItemId> {
    pub input: Input,
    pub request_id: Option<I>,
}
/// Acceptance is durable; it does not imply execution or business completion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentReceipt<I = ItemId> {
    pub agent_id: SessionId,
    pub input_item_id: I,
}

/// A trusted program acting on behalf of one Session. Construct only through App.
#[derive(Clone)]
pub struct Collaboration<'a> {
    app: &'a App,
    source: ItemRef,
}
impl App {
    /// Act as this Session's trusted host, using an existing accepted user input as provenance.
    ///
    /// Possession of App is the trust boundary, not knowledge of the input ID. Each operation
    /// rechecks the owner, source, topology and Stop barriers; this does not authorize RPC users.
    pub async fn collaboration(
        &self,
        owner: SessionId,
        source: ItemId,
    ) -> Result<Collaboration<'_>> {
        let source = ItemRef {
            session_id: owner,
            item_id: source,
            content_index: None,
        };
        self.ensure_open()?;
        self.store.read_host_source(source.clone()).await?;
        Ok(Collaboration { app: self, source })
    }
}
impl<'a> Collaboration<'a> {
    async fn accept_input(&self, id: OperationId, action: HostAction) -> Result<AgentReceipt> {
        let operation = HostOperation {
            id,
            source: self.source.clone(),
            action,
        };
        let weight = serde_json::to_vec(&operation)
            .map_err(|e| AshError::Config(e.into()))?
            .len();
        if matches!(&operation.action, HostAction::Deliver { .. }) {
            self.app.ensure_open()?;
            let permit = self.app.write_budget(weight)?;
            self.app.store.deliver_host(operation, permit).await
        } else {
            self.app.create_host_agent(operation, weight).await
        }
    }
    /// Atomically accept a direct child and its first task, using the current child model default.
    /// Exact retries return the original receipt even after target deletion; they never restart work.
    pub async fn create(&self, id: OperationId, request: CreateAgent) -> Result<AgentReceipt> {
        self.accept_input(id, HostAction::Create(request)).await
    }
    /// Create in an already registered resource Project without changing ownership or permissions.
    /// The workspace is part of the operation identity; retries never rebind an existing child.
    pub async fn create_in_workspace(
        &self,
        id: OperationId,
        request: CreateAgent,
        workspace: ProjectId,
    ) -> Result<AgentReceipt> {
        self.accept_input(id, HostAction::CreateInWorkspace { request, workspace })
            .await
    }

    /// Queue a task for a direct child without interrupting its current execution.
    pub async fn followup(
        &self,
        id: OperationId,
        target: SessionId,
        task: AgentTask,
    ) -> Result<AgentReceipt> {
        self.deliver(id, target, task, DeliveryMode::Followup).await
    }
    /// Deliver background input to a parent or direct child without starting idle work.
    pub async fn inject(
        &self,
        id: OperationId,
        target: SessionId,
        input: Input,
    ) -> Result<AgentReceipt> {
        self.deliver(
            id,
            target,
            AgentTask {
                input,
                request_id: None,
            },
            DeliveryMode::Inject,
        )
        .await
    }
    async fn deliver(
        &self,
        id: OperationId,
        target: SessionId,
        task: AgentTask,
        mode: DeliveryMode,
    ) -> Result<AgentReceipt> {
        self.accept_input(id, HostAction::Deliver { target, task, mode })
            .await
    }
    /// Read only this Session, its parent and its direct children; never schedules work.
    pub async fn list(&self) -> Result<Vec<SessionView>> {
        self.app.ensure_open()?;
        self.app.store.read_host_members(self.source.clone()).await
    }
    /// Interrupt the accepted execution, not an unrelated execution started by a later task.
    pub async fn interrupt(&self, id: OperationId, target: SessionId) -> Result<()> {
        let operation = HostOperation {
            id,
            source: self.source.clone(),
            action: HostAction::Interrupt { target },
        };
        self.app.ensure_open()?;
        if let Some(settled) = self.app.store.interrupt_host(operation).await? {
            self.app.wait_for_stop(settled).await?;
        }
        Ok(())
    }
    /// Process-local, bounded waiting. Cancellation never stops the targets.
    pub async fn wait(
        &self,
        request: WaitAgents,
        cancellation: CancellationToken,
    ) -> Result<WaitResult> {
        self.app.ensure_open()?;
        let permit = self
            .app
            .write_budget(request.agent_ids.as_ref().map_or(0, |ids| ids.len() * 16))?;
        self.app
            .store
            .wait_for_agents(self.source.clone(), request, cancellation, permit)
            .await
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum HostAction<I = ItemId> {
    Create(CreateAgent<I>),
    CreateInWorkspace {
        request: CreateAgent<I>,
        workspace: ProjectId,
    },
    Deliver {
        target: SessionId,
        task: AgentTask<I>,
        mode: DeliveryMode,
    },
    Interrupt {
        target: SessionId,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryMode {
    Followup,
    Inject,
}
impl From<DeliveryMode> for ash_core::InputMode {
    fn from(value: DeliveryMode) -> Self {
        match value {
            DeliveryMode::Followup => Self::Followup,
            DeliveryMode::Inject => Self::Inject,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HostOperation<S = ItemRef, I = ItemId> {
    pub id: OperationId,
    pub source: S,
    pub action: HostAction<I>,
}
impl HostOperation {
    pub fn identity(&self, kind: &str) -> uuid::Uuid {
        uuid::Uuid::new_v5(
            &self.id.0,
            format!("ash.host.{kind}/{}", self.source.session_id).as_bytes(),
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum OperationReceipt<I = ItemId, E = TurnRef> {
    Input(AgentReceipt<I>),
    Interrupted {
        target: SessionId,
        execution: Option<E>,
    },
}

pub(crate) enum Invocation {
    Tool(ToolContext),
    Host(ItemRef),
}
/// ToolContext is an execution-local engine projection, not a persisted Message/Part.
pub(crate) fn invocation_ref(context: &ToolContext) -> InvocationRef {
    InvocationRef {
        session_id: context.session_id,
        turn_id: context.turn_id,
        tool_item_id: ItemId::from(uuid::Uuid::from(context.part_id)),
    }
}

impl Runtime {
    pub(crate) async fn validate_invocation(
        &self,
        invocation: &Invocation,
    ) -> Result<crate::Session> {
        let context = match invocation {
            Invocation::Host(source) => return self.store.read_host_source(source.clone()).await,
            Invocation::Tool(context) => context,
        };
        self.validate_context(context)?;
        let owner = self.store.session(context.session_id).await?;
        if self.is_stopping(&owner) {
            return Err(AppError::Busy.into());
        }
        Ok(owner)
    }
}

pub use crate::waiting::{AgentState, TargetState, WaitAgents, WaitReason, WaitResult};
