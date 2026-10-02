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
    pub profile: String,
    pub state: &'static str,
    pub queued: usize,
    pub pending_results: usize,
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
    pub input_id: ash_core::TurnId,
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
