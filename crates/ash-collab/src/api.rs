use ash_core::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitArgs {
    pub agents: Option<Vec<String>>,
}

fn default_profile() -> String {
    "default".into()
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentArgs {
    #[serde(default = "default_profile")]
    #[schemars(
        description = "Exact profile identifier, for example default or review. Omit for default."
    )]
    pub profile: String,
    pub prompt: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageArgs {
    pub agent_id: SessionId,
    pub message: ash_core::Input,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListArgs {
    pub agent_id: Option<SessionId>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveArgs {
    pub agent_id: SessionId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Unavailable,
    Idle,
    Running,
    Cancelling,
    Compacting,
    Closing,
    Closed,
}

impl From<ash_core::SessionPhase> for AgentState {
    fn from(phase: ash_core::SessionPhase) -> Self {
        match phase {
            ash_core::SessionPhase::Idle => Self::Idle,
            ash_core::SessionPhase::Running { .. } => Self::Running,
            ash_core::SessionPhase::Cancelling { .. } => Self::Cancelling,
            ash_core::SessionPhase::Compacting => Self::Compacting,
            ash_core::SessionPhase::Closing => Self::Closing,
            ash_core::SessionPhase::Closed => Self::Closed,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AgentInfo {
    pub id: SessionId,
    pub agent: String,
    pub parent: Option<String>,
    pub profile: String,
    pub state: AgentState,
    pub queued: usize,
}

#[derive(Debug, Serialize)]
pub struct CreatedAgent {
    #[serde(flatten)]
    pub info: AgentInfo,
    pub created: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct MessageAccepted {
    pub agent: String,
    pub accepted: bool,
}

#[derive(Debug, Serialize)]
pub struct RemovedAgent {
    pub agent: String,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Listing {
    Agent(AgentInfo),
    Children {
        agent: String,
        parent: Option<String>,
        agents: Vec<AgentInfo>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Received,
    NoMessages,
}

#[derive(Debug, Serialize)]
pub struct AgentWaitResult {
    pub id: SessionId,
    pub agent: String,
    pub state: AgentState,
    pub last_result: Option<ash_core::ExecutionStatus>,
    pub message_status: MessageStatus,
}
