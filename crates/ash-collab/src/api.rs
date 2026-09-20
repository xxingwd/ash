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
