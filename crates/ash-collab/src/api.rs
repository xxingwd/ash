use ash_core::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
    pub message: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaitArgs {
    pub agent_id: SessionId,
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

#[derive(Debug, Serialize)]
pub struct AgentInfo {
    #[serde(skip)]
    pub id: SessionId,
    pub agent: String,
    pub parent: Option<String>,
    pub profile: Option<String>,
    pub state: &'static str,
    pub unread: bool,
    pub started: bool,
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
    pub action: &'static str,
    pub message_id: String,
}

#[derive(Debug, Serialize)]
pub struct RemovedAgent {
    pub agent: String,
}

#[derive(Debug, Serialize)]
pub struct Received {
    pub agent: String,
    pub result: Option<ReceivedMessage>,
    pub state: &'static str,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct ReceivedMessage {
    pub message_id: String,
    pub sender: String,
    pub source: crate::MessageSource,
    pub message: String,
    pub status: crate::ExecutionStatus,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Listing {
    Agent(AgentInfo),
    Children {
        agent: String,
        parent: Option<String>,
        agents: Vec<AgentInfo>,
        pending: Vec<NamedPendingWork>,
    },
}

#[derive(Debug, Serialize)]
pub struct NamedPendingWork {
    pub owner: String,
    pub agent: String,
    pub state: crate::PendingState,
}
