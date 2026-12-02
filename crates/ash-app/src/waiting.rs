//! Process-local collaboration waits. Durable inputs live in Store.
use crate::{
    runtime::{Reply, Runtime},
    storage::{Result, Store},
};
use ash_core::{
    AppError, AshError, CancellationToken, ItemRef, SessionId, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, Notify, OwnedSemaphorePermit};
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

const HOST_WAIT_LIMIT: usize = 128;

pub(crate) struct HostWaitRequest {
    source: ItemRef,
    request: WaitAgents,
    cancellation: CancellationToken,
    reply: Reply<WaitResult>,
    _permit: Option<OwnedSemaphorePermit>,
}

struct WakeWaits<'a>(&'a Notify);
impl Drop for WakeWaits<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl Store {
    pub(crate) async fn wait_for_agents(
        &self,
        source: ItemRef,
        request: WaitAgents,
        cancellation: CancellationToken,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<WaitResult> {
        if cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        let _wake_on_drop = WakeWaits(&self.input_changes.ready);
        let (reply, receive) = oneshot::channel();
        {
            let flags = self.control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let mut pending = self.pending_host_waits.lock();
            pending.retain(|wait| !wait.reply.is_closed());
            if pending.len() >= HOST_WAIT_LIMIT {
                return Err(AppError::Overloaded.into());
            }
            pending.push(HostWaitRequest {
                source,
                request,
                cancellation: cancellation.clone(),
                reply,
                _permit: permit,
            });
        }
        self.input_changes.ready.notify_one();
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(AshError::Cancelled),
            result = receive => result.map_err(|_| AppError::StorageUnavailable)?,
        }
    }
}

pub(crate) struct HostWait {
    pub id: uuid::Uuid,
    pub source: ash_core::ItemRef,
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

impl WaitReason {
    fn diagnostic(&self) -> &'static str {
        match self {
            Self::InputAvailable => "input_available",
            Self::TargetReady => "target_ready",
            Self::TimedOut => "timed_out",
            Self::NoTargets => "no_targets",
        }
    }
}

impl AgentWait {
    fn log(&self, phase: &'static str, outcome: &'static str) {
        tracing::debug!(target: "ash_app::execution", phase, session_id = %self.context.session_id, execution_id = %self.context.turn_id, part_id = %self.context.part_id, outcome, targets = self.targets.len());
    }
}

impl HostWait {
    fn log(&self, phase: &'static str, outcome: &'static str) {
        tracing::debug!(target: "ash_app::execution", phase, wait_id = %self.id, session_id = %self.source.session_id, item_id = %self.source.item_id, outcome, targets = self.targets.len());
    }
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
        wait.log("agent_wait", "started");
        match self.wait_output(&wait).await {
            Ok(Some((output, reason))) => {
                wait.log("agent_wait_resolved", reason.diagnostic());
                let _ = wait.reply.send(Ok(output));
            }
            Err(error) => {
                wait.log("agent_wait_resolved", "failed");
                let _ = wait.reply.send(Err(error));
            }
            Ok(None) => {
                let owners = self
                    .agent_waits
                    .iter()
                    .map(|w| crate::operations::invocation_ref(&w.context).turn_id)
                    .collect::<std::collections::HashSet<_>>();
                if !owners.contains(&crate::operations::invocation_ref(&wait.context).turn_id)
                    && owners.len() >= 32
                {
                    wait.log("agent_wait_resolved", "overloaded");
                    let _ = wait.reply.send(Err(AppError::Overloaded.into()));
                } else {
                    self.agent_waits.push(wait);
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
        if args.agent_ids.as_ref().is_some_and(|ids| {
            ids.len() > 200 || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
        }) {
            return Err(AshError::Config(
                "agent_ids must contain at most 200 distinct agents".into(),
            ));
        }
        let targets = self
            .store
            .read_wait_targets(
                source.root_id,
                source.id,
                args.agent_ids,
                self.active.keys().copied().collect(),
            )
            .await?;
        Ok((targets, Instant::now() + Duration::from_secs(seconds)))
    }

    async fn wait_output(&self, wait: &AgentWait) -> Result<Option<(ToolOutput, WaitReason)>> {
        self.validate_context(&wait.context)?;
        let input_available = self
            .collaboration_input_available(wait.context.session_id)
            .await?;
        self.wait_result(&wait.targets, wait.deadline, input_available)
            .await?
            .map(|output| {
                serde_json::to_string(&output)
                    .map(|text| (text.into(), output.reason))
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
        let active = ids
            .iter()
            .copied()
            .filter(|id| self.active.contains_key(id))
            .collect();
        let targets = self.store.read_wait_states(ids.to_vec(), active).await?;
        let ready = targets.iter().any(|target| {
            matches!(
                target.state,
                AgentState::Idle | AgentState::Deleted | AgentState::Paused
            )
        });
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

    pub(crate) async fn register_host_waits(&mut self) {
        let pending = std::mem::take(&mut *self.store.pending_host_waits.lock());
        for HostWaitRequest {
            source,
            request,
            cancellation,
            reply,
            _permit,
        } in pending
        {
            if !reply.is_closed() {
                self.wait_host(uuid::Uuid::new_v4(), source, request, cancellation, reply)
                    .await;
            }
        }
    }

    pub(crate) async fn wait_host(
        &mut self,
        id: uuid::Uuid,
        source: ash_core::ItemRef,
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
        let wait = HostWait {
            id,
            source,
            cancellation,
            targets,
            deadline,
            reply,
        };
        wait.log("host_wait", "started");
        if wait.cancellation.is_cancelled() {
            wait.log("host_wait_resolved", "cancelled");
            let _ = wait.reply.send(Err(AshError::Cancelled));
            return;
        }
        if wait.reply.is_closed() {
            wait.log("host_wait_resolved", "caller_gone");
            return;
        }
        self.host_waits.retain(|wait| {
            if wait.reply.is_closed() {
                let outcome = if wait.cancellation.is_cancelled() {
                    "cancelled"
                } else {
                    "caller_gone"
                };
                wait.log("host_wait_resolved", outcome);
                false
            } else {
                true
            }
        });
        match self.wait_result(&wait.targets, wait.deadline, false).await {
            Ok(Some(result)) => {
                wait.log("host_wait_resolved", result.reason.diagnostic());
                let _ = wait.reply.send(Ok(result));
            }
            Ok(None) if self.host_waits.len() < HOST_WAIT_LIMIT => self.host_waits.push(wait),
            Ok(None) => {
                wait.log("host_wait_resolved", "overloaded");
                let _ = wait.reply.send(Err(AppError::Overloaded.into()));
            }
            Err(error) => {
                wait.log("host_wait_resolved", "failed");
                let _ = wait.reply.send(Err(error));
            }
        }
    }
    pub(crate) async fn settle_agent_waits(&mut self) {
        for wait in std::mem::take(&mut self.host_waits) {
            if wait.reply.is_closed() {
                let outcome = if wait.cancellation.is_cancelled() {
                    "cancelled"
                } else {
                    "caller_gone"
                };
                wait.log("host_wait_resolved", outcome);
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
                    wait.log("host_wait_resolved", result.reason.diagnostic());
                    let _ = wait.reply.send(Ok(result));
                }
                Err(error) => {
                    let outcome = if matches!(error, AshError::Cancelled) {
                        "cancelled"
                    } else {
                        "failed"
                    };
                    wait.log("host_wait_resolved", outcome);
                    let _ = wait.reply.send(Err(error));
                }
            }
        }
        for wait in std::mem::take(&mut self.agent_waits) {
            if wait.reply.is_closed() {
                wait.log("agent_wait_resolved", "caller_gone");
                continue;
            }
            match self.wait_output(&wait).await {
                Ok(None) => self.agent_waits.push(wait),
                Ok(Some((output, reason))) => {
                    wait.log("agent_wait_resolved", reason.diagnostic());
                    let _ = wait.reply.send(Ok(output));
                }
                Err(error) => {
                    let outcome = if matches!(error, AshError::Cancelled) {
                        "cancelled"
                    } else {
                        "failed"
                    };
                    wait.log("agent_wait_resolved", outcome);
                    let _ = wait.reply.send(Err(error));
                }
            }
        }
    }
}
