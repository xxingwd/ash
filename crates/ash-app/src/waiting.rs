//! Execution-scoped, non-durable collaboration waits. Durable inputs live in Store.
use crate::{
    runtime::{Reply, Runtime},
    storage::Result,
};
use ash_core::{AppError, AshError, SessionId, ToolContext, ToolOutput};
use serde::{Deserialize, Serialize};
use tokio::time::{Duration, Instant};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WaitArgs {
    /// Direct child IDs to wait for (at most 200 distinct IDs). Omit to select children currently running or with pending startable input; the selection is fixed for this call.
    pub agent_ids: Option<Vec<SessionId>>,
    /// Timeout in seconds. Defaults to 30; allowed range is 1–300.
    #[schemars(range(min = 1, max = 300))]
    pub timeout: Option<u64>,
}

pub(crate) struct AgentWait {
    pub context: ToolContext,
    pub targets: Vec<SessionId>,
    pub deadline: Instant,
    pub reply: Reply<ToolOutput>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum WaitReason {
    InputAvailable,
    TargetReady,
    TimedOut,
    NoTargets,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum AgentState {
    Running,
    Queued,
    Paused,
    Idle,
    Deleted,
}

#[derive(Serialize)]
struct TargetState {
    agent_id: SessionId,
    #[serde(flatten)]
    state: AgentState,
}

#[derive(Serialize)]
struct WaitOutput {
    reason: WaitReason,
    agents: Vec<TargetState>,
}

impl Runtime {
    pub(crate) async fn wait_agent(
        &mut self,
        context: ToolContext,
        args: WaitArgs,
        reply: Reply<ToolOutput>,
    ) {
        let setup = async {
            self.validate_context(&context)?;
            let seconds = args.timeout.unwrap_or(30);
            if !(1..=300).contains(&seconds) {
                return Err(AshError::Config(
                    "timeout must be between 1 and 300 seconds".into(),
                ));
            }
            let source = self.store.session(context.session_id).await?;
            let targets = match args.agent_ids {
                Some(ids) => {
                    if ids.len() > 200
                        || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
                    {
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
        let mut targets = Vec::new();
        let mut ready = false;
        for id in &wait.targets {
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
        } else if wait.deadline <= Instant::now() {
            WaitReason::TimedOut
        } else {
            return Ok(None);
        };
        Ok(Some(
            serde_json::to_string(&WaitOutput {
                reason,
                agents: targets,
            })
            .map_err(|e| AshError::Config(e.into()))?
            .into(),
        ))
    }

    pub(crate) async fn settle_agent_waits(&mut self) {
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
