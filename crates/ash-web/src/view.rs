use std::sync::Arc;

use ash_core::{ExecutionStatus, SessionId, SessionPhase, SessionView, TurnActivity};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub(crate) struct ProjectResponse {
    pub(crate) directory: String,
    pub(crate) name: Option<String>,
    pub(crate) sessions: Vec<ash_core::SessionSummary>,
    pub(crate) active_sessions: Vec<SessionResponse>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SessionResponse {
    pub(crate) id: SessionId,
    pub(crate) title: Option<String>,
    pub(crate) phase: SessionPhaseResponse,
    pub(crate) queued_turns: usize,
    pub(crate) last_turn: Option<ash_core::TurnId>,
    pub(crate) last_result: Option<ExecutionStatus>,
    pub(crate) stats: ash_core::SessionStats,
    pub(crate) current_input: Option<Arc<ash_core::AcceptedInput>>,
    pub(crate) context: Option<ContextResponse>,
    pub(crate) activity: Option<TurnActivity>,
    pub(crate) collaboration: Option<CollaborationResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionPhaseResponse {
    Idle,
    Running,
    Cancelling,
    Compacting,
    Closing,
    Closed,
}

#[derive(Debug, Serialize)]
pub(crate) struct ContextResponse {
    pub(crate) tokens: u64,
    pub(crate) limit: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct CollaborationResponse {
    pub(crate) lifecycle: CollaborationLifecycleResponse,
    pub(crate) agents: Vec<AgentResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CollaborationLifecycleResponse {
    Open,
    Closing,
    Unavailable,
}

#[derive(Debug, Serialize)]
pub(crate) struct AgentResponse {
    pub(crate) id: SessionId,
    pub(crate) name: String,
    pub(crate) profile: String,
    pub(crate) phase: Option<SessionPhaseResponse>,
    pub(crate) queued_turns: Option<usize>,
    pub(crate) last_result: Option<ExecutionStatus>,
    pub(crate) current_input: Option<Arc<ash_core::AcceptedInput>>,
}

impl From<&SessionView> for SessionResponse {
    fn from(view: &SessionView) -> Self {
        let snapshot = &view.session;
        let phase = session_phase(snapshot.phase);
        let activity = snapshot.phase.current_turn().map(|(_, activity)| activity);
        let collaboration = view.collaboration.as_ref().map(|collaboration| {
            let lifecycle = match collaboration.lifecycle {
                ash_core::CollaborationLifecycle::Open => CollaborationLifecycleResponse::Open,
                ash_core::CollaborationLifecycle::Closing => {
                    CollaborationLifecycleResponse::Closing
                }
                ash_core::CollaborationLifecycle::Unavailable => {
                    CollaborationLifecycleResponse::Unavailable
                }
            };
            CollaborationResponse {
                lifecycle,
                agents: collaboration
                    .agents
                    .iter()
                    .map(|agent| AgentResponse {
                        id: agent.info.identity.id(),
                        name: agent.info.name.clone(),
                        profile: agent.info.profile.clone(),
                        phase: agent
                            .session
                            .as_ref()
                            .map(|session| session_phase(session.phase)),
                        queued_turns: agent.session.as_ref().map(|session| session.queued_turns),
                        last_result: agent
                            .session
                            .as_ref()
                            .and_then(|session| session.last_result),
                        current_input: agent
                            .session
                            .as_ref()
                            .and_then(|session| session.current_input.clone()),
                    })
                    .collect(),
            }
        });
        Self {
            id: snapshot.identity.id(),
            title: snapshot.title.clone(),
            phase,
            queued_turns: snapshot.queued_turns,
            last_turn: snapshot.last_turn,
            last_result: snapshot.last_result,
            stats: snapshot.stats,
            current_input: snapshot.current_input.clone(),
            context: snapshot.context.map(|context| ContextResponse {
                tokens: context.tokens,
                limit: context.limit,
            }),
            activity,
            collaboration,
        }
    }
}

fn session_phase(phase: SessionPhase) -> SessionPhaseResponse {
    match phase {
        SessionPhase::Idle => SessionPhaseResponse::Idle,
        SessionPhase::Running { .. } => SessionPhaseResponse::Running,
        SessionPhase::Cancelling { .. } => SessionPhaseResponse::Cancelling,
        SessionPhase::Compacting => SessionPhaseResponse::Compacting,
        SessionPhase::Closing => SessionPhaseResponse::Closing,
        SessionPhase::Closed => SessionPhaseResponse::Closed,
    }
}
