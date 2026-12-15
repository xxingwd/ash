use ash_agent::Profile;
use ash_core::{ProjectId, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotConfiguration {
    pub name: String,
    pub model: Option<String>,
    pub profile: BotProfile,
    pub allowed_projects: Vec<ProjectId>,
    pub enabled: bool,
}

#[cfg(test)]
#[test]
fn bot_configuration_requires_explicit_enabled() {
    let mut value = serde_json::json!({
        "name": "bot", "model": null,
        "profile": {"description": "d", "instructions": "i", "tools": [], "skills": [], "mcp_servers": []},
        "allowed_projects": []
    });
    assert!(serde_json::from_value::<BotConfiguration>(value.clone()).is_err());
    value["enabled"] = serde_json::json!(false);
    assert!(
        !serde_json::from_value::<BotConfiguration>(value)
            .unwrap()
            .enabled
    );
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BotProfile {
    pub description: String,
    pub instructions: String,
    pub tools: Vec<String>,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
}

impl BotProfile {
    pub fn builtin() -> Result<Self> {
        Self::from_agent(&Profile::builtin("bot")?)
    }

    fn from_agent(profile: &Profile) -> Result<Self> {
        let (Some(tools), Some(skills), Some(mcp_servers)) =
            (profile.tools(), profile.skills(), profile.mcp_servers())
        else {
            return Err(AshError::Config(
                "Bot Profile 必须显式设置工具、Skills 和 MCP 列表".into(),
            ));
        };
        Ok(Self {
            description: profile.description().to_owned(),
            instructions: profile.instructions().to_owned(),
            tools: tools.to_vec(),
            skills: skills.to_vec(),
            mcp_servers: mcp_servers.to_vec(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CreateBot {
    pub id: SessionId,
    pub config: BotConfiguration,
}

use crate::storage::Result;
use ash_core::AshError;

pub(crate) enum BotMutation {
    Configure {
        config: Box<BotConfiguration>,
        revision: u64,
    },
    Enable(bool),
}

pub(crate) fn validate_config(mut config: BotConfiguration) -> Result<BotConfiguration> {
    if config.name.trim().is_empty() || config.name.len() > 200 {
        return Err(AshError::Config("Bot name must contain 1–200 bytes".into()));
    }
    let mut seen = std::collections::HashSet::new();
    if config.allowed_projects.iter().any(|id| !seen.insert(*id)) {
        return Err(AshError::Config("duplicate allowed project".into()));
    }
    config.allowed_projects.sort_by_key(ToString::to_string);
    config.name = config.name.trim().to_owned();
    config.profile = BotProfile::builtin()?;
    Ok(config)
}
