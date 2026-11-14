//! Process-local collaboration waits. Durable inputs live in Store.
use crate::{
    runtime::{Reply, Runtime},
    storage::Result,
};
use ash_core::{AppError, AshError, SessionId, ToolContext, ToolOutput};
use serde::{Deserialize, Serialize};
use tokio::time::{Duration, Instant};

#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitAgents {
    /// Direct child IDs to wait for (at most 200 distinct IDs). Omit to select children currently running or with pending startable input; the selection is fixed for this call.
    pub agent_ids: Option<Vec<SessionId>>,
    /// Timeout in seconds. Defaults to 30; allowed range is 1–300.
    #[schemars(range(min = 1, max = 300))]
    pub timeout: Option<u64>,
}

pub(crate) type WaitArgs = WaitAgents;

pub(crate) struct AgentWait {
    pub context: ToolContext,
    pub targets: Vec<SessionId>,
    pub deadline: Instant,
    pub reply: Reply<ToolOutput>,
}

pub(crate) struct HostWait {
    pub id: uuid::Uuid,
    pub source: ash_core::MessageRef,
    pub cancellation: ash_core::CancellationToken,
    pub targets: Vec<SessionId>,
    pub deadline: Instant,
    pub reply: Reply<WaitResult>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    InputAvailable,
    TargetReady,
    TimedOut,
    NoTargets,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AgentState {
    Running,
    Queued,
    Paused,
    Idle,
    Deleted,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TargetState {
    pub agent_id: SessionId,
    #[serde(flatten)]
    pub state: AgentState,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WaitResult {
    pub reason: WaitReason,
    pub agents: Vec<TargetState>,
}

impl Runtime {
    pub(crate) async fn wait_agent(
        &mut self,
        context: ToolContext,
        args: WaitArgs,
        reply: Reply<ToolOutput>,
    ) {
        let setup = self
            .wait_setup(&crate::operations::Invocation::Tool(context.clone()), args)
            .await;
        let (targets, deadline) = match setup {
            Ok(value) => value,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let wait = AgentWait {
            context,
            targets,
            deadline,
            reply,
        };
        match self.wait_output(&wait).await {
            Ok(Some(output)) => {
                let _ = wait.reply.send(Ok(output));
            }
            Err(error) => {
                let _ = wait.reply.send(Err(error));
            }
            Ok(None) => {
                let owners = self
                    .agent_waits
                    .iter()
                    .map(|w| w.context.message_id)
                    .collect::<std::collections::HashSet<_>>();
                if !owners.contains(&wait.context.message_id) && owners.len() >= 32 {
                    let _ = wait.reply.send(Err(AppError::Overloaded.into()));
                } else {
                    self.agent_waits.push(wait);
                    self.scheduler.wake();
                }
            }
        }
    }

    async fn wait_setup(
        &self,
        invocation: &crate::operations::Invocation,
        args: WaitAgents,
    ) -> Result<(Vec<SessionId>, Instant)> {
        let source = self.validate_invocation(invocation).await?;
        let seconds = args.timeout.unwrap_or(30);
        if !(1..=300).contains(&seconds) {
            return Err(AshError::Config(
                "timeout must be between 1 and 300 seconds".into(),
            ));
        }
        let targets = match args.agent_ids {
            Some(ids) => {
                if ids.len() > 200 || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id)) {
                    return Err(AshError::Config(
                        "agent_ids must contain at most 200 distinct agents".into(),
                    ));
                }
                for id in &ids {
                    match self.store.session(*id).await {
                        Ok(target) if target.parent_id == Some(source.id) => {}
                        Err(AshError::App(AppError::NotFound)) => {}
                        Ok(_) => return Err(AppError::Forbidden.into()),
                        Err(error) => return Err(error),
                    }
                }
                ids
            }
            None => {
                let mut ids = Vec::new();
                for session in self.store.sessions(None, Some(source.root_id)).await? {
                    if session.parent_id == Some(source.id)
                        && (self.active.contains_key(&session.id)
                            || self
                                .store
                                .startable_input_pending(session.selected_branch_id)
                                .await?)
                    {
                        ids.push(session.id);
                    }
                }
                ids
            }
        };
        Ok((targets, Instant::now() + Duration::from_secs(seconds)))
    }

    async fn wait_output(&self, wait: &AgentWait) -> Result<Option<ToolOutput>> {
        self.validate_context(&wait.context)?;
        let active = self
            .active
            .get(&wait.context.session_id)
            .ok_or(AppError::Conflict)?;
        let input_available = self
            .store
            .input_receivable(active.message.branch_id, active.message.id)
            .await?;
        self.wait_result(&wait.targets, wait.deadline, input_available)
            .await?
            .map(|output| {
                serde_json::to_string(&output)
                    .map(Into::into)
                    .map_err(|e| AshError::Config(e.into()))
            })
            .transpose()
    }
    async fn wait_result(
        &self,
        ids: &[SessionId],
        deadline: Instant,
        input_available: bool,
    ) -> Result<Option<WaitResult>> {
        let mut targets = Vec::new();
        let mut ready = false;
        for id in ids {
            let state = match self.store.session(*id).await {
                Err(AshError::App(AppError::NotFound)) => AgentState::Deleted,
                Err(error) => return Err(error),
                Ok(_) if self.active.contains_key(id) => AgentState::Running,
                Ok(target)
                    if self
                        .store
                        .startable_input_pending(target.selected_branch_id)
                        .await? =>
                {
                    if self.scheduler.is_enabled(id) {
                        AgentState::Queued
                    } else {
                        AgentState::Paused
                    }
                }
                Ok(_) if self.scheduler.is_paused(id) => AgentState::Paused,
                Ok(_) => AgentState::Idle,
            };
            ready |= matches!(
                state,
                AgentState::Idle | AgentState::Deleted | AgentState::Paused
            );
            targets.push(TargetState {
                agent_id: *id,
                state,
            });
        }
        let reason = if input_available {
            WaitReason::InputAvailable
        } else if targets.is_empty() {
            WaitReason::NoTargets
        } else if ready {
            WaitReason::TargetReady
        } else if deadline <= Instant::now() {
            WaitReason::TimedOut
        } else {
            return Ok(None);
        };
        Ok(Some(WaitResult {
            reason,
            agents: targets,
        }))
    }

    pub(crate) async fn wait_host(
        &mut self,
        id: uuid::Uuid,
        source: ash_core::MessageRef,
        request: WaitAgents,
        cancellation: ash_core::CancellationToken,
        reply: Reply<WaitResult>,
    ) {
        let setup = self
            .wait_setup(
                &crate::operations::Invocation::Host(source.clone()),
                request,
            )
            .await;
        let (targets, deadline) = match setup {
            Ok(value) => value,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if cancellation.is_cancelled() {
            let _ = reply.send(Err(AshError::Cancelled));
            return;
        }
        if reply.is_closed() {
            return;
        }
        self.host_waits.retain(|wait| !wait.reply.is_closed());
        match self.wait_result(&targets, deadline, false).await {
            Ok(Some(result)) => {
                let _ = reply.send(Ok(result));
            }
            Ok(None) if self.host_waits.len() < 128 => self.host_waits.push(HostWait {
                id,
                source,
                cancellation,
                targets,
                deadline,
                reply,
            }),
            Ok(None) => {
                let _ = reply.send(Err(AppError::Overloaded.into()));
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }
    pub(crate) async fn settle_agent_waits(&mut self) {
        for wait in std::mem::take(&mut self.host_waits) {
            if wait.reply.is_closed() {
                continue;
            }
            let result = async {
                if wait.cancellation.is_cancelled() {
                    return Err(AshError::Cancelled);
                }
                self.validate_invocation(&crate::operations::Invocation::Host(wait.source.clone()))
                    .await?;
                self.wait_result(&wait.targets, wait.deadline, false).await
            }
            .await;
            match result {
                Ok(None) => self.host_waits.push(wait),
                Ok(Some(result)) => {
                    let _ = wait.reply.send(Ok(result));
                }
                Err(error) => {
                    let _ = wait.reply.send(Err(error));
                }
            }
        }
        for wait in std::mem::take(&mut self.agent_waits) {
            if wait.reply.is_closed() {
                continue;
            }
            match self.wait_output(&wait).await {
                Ok(None) => self.agent_waits.push(wait),
                Ok(Some(output)) => {
                    let _ = wait.reply.send(Ok(output));
                }
                Err(error) => {
                    let _ = wait.reply.send(Err(error));
                }
            }
        }
    }
}
