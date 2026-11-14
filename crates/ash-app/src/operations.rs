//! Trusted, session-scoped collaboration for embedded App callers.
//!
//! A handle delegates on behalf of its owner Session; the real input reference is
//! provenance, not proof that a model requested the operation. Handles are never
//! deserialized from RPC. Mutation identities survive until the owner is deleted.
use crate::{
    runtime::{Command, Reply, Runtime},
    storage::Result,
    App, SessionView,
};
use ash_core::{
    AppError, AshError, CancellationToken, Input, MessageId, MessageRef, SessionId, ToolContext,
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
#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
    pub name: String,
    pub input: Input,
    pub profile: Option<AgentProfile>,
    pub request_id: Option<MessageId>,
}
/// A new task for an existing direct child; Bots must bind the original channel request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTask {
    pub input: Input,
    pub request_id: Option<MessageId>,
}
/// Acceptance is durable; it does not imply execution or business completion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentReceipt {
    pub agent_id: SessionId,
    pub message_id: MessageId,
}

/// A trusted program acting on behalf of one Session. Construct only through App.
#[derive(Clone)]
pub struct Collaboration<'a> {
    app: &'a App,
    source: MessageRef,
}
impl App {
    /// Act as this Session's trusted host, using an existing accepted user input as provenance.
    ///
    /// Possession of App is the trust boundary, not knowledge of the input ID. Each operation
    /// rechecks the owner, source, topology and Stop barriers; this does not authorize RPC users.
    pub async fn collaboration(
        &self,
        owner: SessionId,
        source: MessageId,
    ) -> Result<Collaboration<'_>> {
        let source = MessageRef {
            session_id: owner,
            message_id: source,
            part_id: None,
        };
        self.call(false, 0, |reply| {
            Command::Collaboration(HostCommand::Validate(source.clone(), reply))
        })
        .await?;
        Ok(Collaboration { app: self, source })
    }
}
impl Collaboration<'_> {
    async fn mutate(&self, id: OperationId, action: HostAction) -> Result<OperationReceipt> {
        let operation = HostOperation {
            id,
            source: self.source.clone(),
            action,
        };
        let bytes = serde_json::to_vec(&operation)
            .map_err(|e| AshError::Config(e.into()))?
            .len();
        self.app
            .call(false, bytes, |reply| {
                Command::Collaboration(HostCommand::Mutate(operation, reply))
            })
            .await
    }
    /// Atomically accept a direct child and its first task, using the current child model default.
    /// Exact retries return the original receipt even after target deletion; they never restart work.
    pub async fn create(&self, id: OperationId, request: CreateAgent) -> Result<AgentReceipt> {
        match self.mutate(id, HostAction::Create(request)).await? {
            OperationReceipt::Input(receipt) => Ok(receipt),
            _ => Err(AppError::Conflict.into()),
        }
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
        match self
            .mutate(id, HostAction::Deliver { target, task, mode })
            .await?
        {
            OperationReceipt::Input(receipt) => Ok(receipt),
            _ => Err(AppError::Conflict.into()),
        }
    }
    /// Read only this Session, its parent and its direct children; never schedules work.
    pub async fn list(&self) -> Result<Vec<SessionView>> {
        self.app
            .call(false, 0, |reply| {
                Command::Collaboration(HostCommand::List(self.source.clone(), reply))
            })
            .await
    }
    /// Interrupt the accepted execution, not an unrelated execution started by a later task.
    pub async fn interrupt(&self, id: OperationId, target: SessionId) -> Result<()> {
        let operation = HostOperation {
            id,
            source: self.source.clone(),
            action: HostAction::Interrupt { target },
        };
        self.app
            .call(false, 0, |reply| {
                Command::Collaboration(HostCommand::Interrupt(operation, reply))
            })
            .await
    }
    /// Process-local, bounded waiting. Cancellation never stops the targets.
    pub async fn wait(
        &self,
        request: WaitAgents,
        cancellation: CancellationToken,
    ) -> Result<WaitResult> {
        let id = uuid::Uuid::new_v4();
        let registration_cancellation = cancellation.clone();
        let waiting = self.app.call(
            false,
            request.agent_ids.as_ref().map_or(0, |ids| ids.len() * 16),
            |reply| {
                Command::Collaboration(HostCommand::Wait {
                    id,
                    source: self.source.clone(),
                    request,
                    cancellation: registration_cancellation,
                    reply,
                })
            },
        );
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                self.app.call(true, 0, |reply| Command::Collaboration(HostCommand::CancelWait(id, reply))).await?;
                Err(AshError::Cancelled)
            }
            result = waiting => result,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum HostAction {
    Create(CreateAgent),
    Deliver {
        target: SessionId,
        task: AgentTask,
        mode: DeliveryMode,
    },
    Interrupt {
        target: SessionId,
    },
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HostOperation {
    pub id: OperationId,
    pub source: MessageRef,
    pub action: HostAction,
}
impl HostOperation {
    pub fn identity(&self, kind: &str) -> uuid::Uuid {
        uuid::Uuid::new_v5(
            &self.id.0,
            format!("ash.host.{kind}/{}", self.source.session_id).as_bytes(),
        )
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum OperationReceipt {
    Input(AgentReceipt),
    Interrupted {
        target: SessionId,
        execution: Option<MessageId>,
    },
}

pub(crate) enum Invocation {
    Tool(ToolContext),
    Host(MessageRef),
}
impl Invocation {
    pub fn source(&self) -> MessageRef {
        match self {
            Self::Tool(context) => MessageRef {
                session_id: context.session_id,
                message_id: context.message_id,
                part_id: Some(context.part_id),
            },
            Self::Host(source) => source.clone(),
        }
    }
    pub fn owner(&self) -> SessionId {
        self.source().session_id
    }
}

pub(crate) enum HostCommand {
    Validate(MessageRef, Reply<()>),
    Mutate(HostOperation, Reply<OperationReceipt>),
    List(MessageRef, Reply<Vec<SessionView>>),
    Interrupt(HostOperation, Reply<()>),
    Wait {
        id: uuid::Uuid,
        source: MessageRef,
        request: WaitAgents,
        cancellation: CancellationToken,
        reply: Reply<WaitResult>,
    },
    CancelWait(uuid::Uuid, Reply<()>),
}
impl HostCommand {
    pub fn reject(self) {
        macro_rules! reject {
            ($reply:expr) => {
                let _ = $reply.send(Err(AppError::StorageUnavailable.into()));
            };
        }
        match self {
            Self::Validate(_, reply) | Self::Interrupt(_, reply) | Self::CancelWait(_, reply) => {
                reject!(reply);
            }
            Self::Mutate(_, reply) => {
                reject!(reply);
            }
            Self::List(_, reply) => {
                reject!(reply);
            }
            Self::Wait { reply, .. } => {
                reject!(reply);
            }
        }
    }
    pub async fn handle(self, rt: &mut Runtime) {
        match self {
            Self::Validate(source, reply) => {
                let _ = reply.send(
                    rt.validate_invocation(&Invocation::Host(source))
                        .await
                        .map(|_| ()),
                );
            }
            Self::Mutate(operation, reply) => {
                let _ = reply.send(rt.host_mutate(operation).await);
            }
            Self::List(source, reply) => {
                let _ = reply.send(rt.collaboration_list(&Invocation::Host(source)).await);
            }
            Self::Interrupt(operation, reply) => rt.host_interrupt(operation, reply).await,
            Self::Wait {
                id,
                source,
                request,
                cancellation,
                reply,
            } => rt.wait_host(id, source, request, cancellation, reply).await,
            Self::CancelWait(id, reply) => {
                rt.host_waits.retain(|wait| wait.id != id);
                let _ = reply.send(Ok(()));
            }
        }
    }
}

impl Runtime {
    pub(crate) async fn validate_invocation(
        &self,
        invocation: &Invocation,
    ) -> Result<crate::Session> {
        if let Invocation::Tool(context) = invocation {
            self.validate_context(context)?;
        }
        let owner = self.store.session(invocation.owner()).await?;
        if self.is_stopping(&owner) {
            return Err(AppError::Busy.into());
        }
        if let Invocation::Host(source) = invocation {
            self.store.validate_host_source(source.clone()).await?;
        }
        Ok(owner)
    }
    async fn host_mutate(&mut self, operation: HostOperation) -> Result<OperationReceipt> {
        let invocation = Invocation::Host(operation.source.clone());
        self.validate_invocation(&invocation).await?;
        if let Some(receipt) = self.store.replay_operation(operation.clone()).await? {
            return Ok(receipt);
        }
        let receipt = match operation.action.clone() {
            HostAction::Create(request) => {
                self.collaboration_create(&invocation, request, Some(operation))
                    .await?
            }
            HostAction::Deliver { target, task, mode } => {
                self.collaboration_deliver(&invocation, target, task, mode.into(), Some(operation))
                    .await?
            }
            HostAction::Interrupt { .. } => return Err(AppError::Conflict.into()),
        };
        Ok(OperationReceipt::Input(receipt))
    }
    async fn host_interrupt(&mut self, operation: HostOperation, reply: Reply<()>) {
        let result = async {
            let invocation = Invocation::Host(operation.source.clone());
            self.validate_invocation(&invocation).await?;
            if let Some(receipt) = self.store.replay_operation(operation.clone()).await? {
                return match receipt {
                    OperationReceipt::Interrupted { target, execution } => {
                        Ok((target, execution, false))
                    }
                    _ => Err(AppError::Conflict.into()),
                };
            }
            let HostAction::Interrupt { target } = operation.action else {
                return Err(AppError::Conflict.into());
            };
            self.authorize_interrupt(&invocation, target).await?;
            let execution = self.active.get(&target).map(|active| active.message.id);
            self.store
                .record_operation(
                    operation,
                    OperationReceipt::Interrupted { target, execution },
                )
                .await?;
            Ok((target, execution, true))
        }
        .await;
        match result {
            Ok((target, execution, fresh))
                if fresh
                    || execution.is_some_and(|id| {
                        self.active
                            .get(&target)
                            .is_some_and(|active| active.message.id == id)
                    }) =>
            {
                self.stop_scope(target, Some(reply))
            }
            Ok(_) => {
                let _ = reply.send(Ok(()));
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }
    pub(crate) async fn authorize_interrupt(
        &self,
        invocation: &Invocation,
        target: SessionId,
    ) -> Result<()> {
        let owner = self.validate_invocation(invocation).await?;
        let target = self.store.session(target).await?;
        if owner.parent_id.is_some() || target.parent_id != Some(owner.id) {
            return Err(AppError::Forbidden.into());
        }
        if self.is_stopping(&target) {
            return Err(AppError::Busy.into());
        }
        Ok(())
    }
}

pub use crate::waiting::{AgentState, TargetState, WaitAgents, WaitReason, WaitResult};
