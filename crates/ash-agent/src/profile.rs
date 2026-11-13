use std::{collections::HashSet, sync::Arc};

use ash_core::{AshError, Tool};
use serde::{Deserialize, Serialize};

const BUILTINS: [(&str, &str); 4] = [
    ("bot", include_str!("../agents/bot.md")),
    ("default", include_str!("../agents/default.md")),
    ("explore", include_str!("../agents/explore.md")),
    ("review", include_str!("../agents/review.md")),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    name: String,
    description: String,
    instructions: String,
    tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp_servers: Option<Vec<String>>,
    // Persisted profiles written before strict selection existed omit this field
    // and keep the old capability semantics. Parsed profiles always select tools
    // strictly.
    #[serde(default, skip_serializing_if = "is_false")]
    strict_tools: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    description: String,
    tools: Option<String>,
    skills: Option<Vec<String>>,
    mcp_servers: Option<Vec<String>>,
}

impl Profile {
    pub fn parse(name: &str, markdown: &str) -> Result<Self, AshError> {
        validate_name(name)?;
        let (frontmatter, instructions) = crate::frontmatter::parse(markdown)
            .map_err(|error| AshError::Config(format!("profile {name}: {error}").into()))?;
        let metadata: Metadata = serde_yaml::from_str(frontmatter)
            .map_err(|error| AshError::config(format!("invalid profile {name}"), error))?;
        if metadata.description.trim().is_empty() || instructions.trim().is_empty() {
            return Err(AshError::Config(
                format!("profile {name} requires a description and instructions").into(),
            ));
        }
        let tools = metadata.tools.as_deref().map(parse_tools).transpose()?;
        Ok(Self {
            name: name.to_string(),
            description: metadata.description.trim().to_string(),
            instructions: instructions.to_string(),
            tools,
            skills: metadata
                .skills
                .map(|names| parse_names(names, "skills"))
                .transpose()?,
            mcp_servers: metadata
                .mcp_servers
                .map(|names| parse_names(names, "mcp_servers"))
                .transpose()?,
            strict_tools: true,
        })
    }

    /// Validate and normalize a profile received through the public configuration API.
    ///
    /// Unlike persisted profiles deserialized from older snapshots, configuration profiles
    /// always use strict tool selection.
    pub fn validate_configuration(mut self) -> Result<Self, AshError> {
        validate_name(&self.name)?;
        if self.description.trim().is_empty() {
            return Err(AshError::Config(
                "profile requires a non-empty description".into(),
            ));
        }
        if self.instructions.trim().is_empty() {
            return Err(AshError::Config(
                "profile requires non-empty instructions".into(),
            ));
        }
        self.description = self.description.trim().to_owned();
        self.tools = self
            .tools
            .take()
            .map(|names| parse_names(names, "tools"))
            .transpose()?;
        self.skills = self
            .skills
            .take()
            .map(|names| parse_names(names, "skills"))
            .transpose()?;
        self.mcp_servers = self
            .mcp_servers
            .take()
            .map(|names| parse_names(names, "mcp_servers"))
            .transpose()?;
        self.strict_tools = true;
        Ok(self)
    }

    #[cfg(test)]
    pub(crate) fn legacy(name: &str, markdown: &str) -> Result<Self, AshError> {
        let mut profile = Self::parse(name, markdown)?;
        profile.strict_tools = false;
        Ok(profile)
    }

    pub fn builtin(name: &str) -> Result<Self, AshError> {
        let (_, markdown) = BUILTINS
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .ok_or_else(|| {
                AshError::Config(
                    format!(
                        "unknown profile: {name}; available: {}",
                        BUILTINS
                            .iter()
                            .map(|(name, _)| *name)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                    .into(),
                )
            })?;
        Self::parse(name, markdown)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    /// Skills visible to this profile. None preserves the host's default catalog.
    pub fn skills(&self) -> Option<&[String]> {
        self.skills.as_deref()
    }

    /// MCP services visible to this profile. An empty list selects no services.
    pub fn mcp_servers(&self) -> Option<&[String]> {
        self.mcp_servers.as_deref()
    }

    /// Local and collaboration tools selected by the profile. None selects every tool.
    pub(crate) fn tools(&self) -> Option<&[String]> {
        self.tools.as_deref()
    }

    /// Strict profiles cannot gain unlisted local or collaboration tools from skills.
    pub(crate) fn strict_tools(&self) -> bool {
        self.strict_tools
    }

    pub(crate) fn select_tools(
        &self,
        available: &[Arc<dyn Tool>],
    ) -> Result<Vec<Arc<dyn Tool>>, AshError> {
        let Some(names) = &self.tools else {
            return Ok(available.to_vec());
        };
        let unknown = names
            .iter()
            .filter(|name| !available.iter().any(|tool| tool.name() == name.as_str()))
            .collect::<Vec<_>>();
        if !unknown.is_empty() {
            return Err(AshError::Config(
                format!(
                    "profile {} references unavailable tools: {unknown:?}",
                    self.name
                )
                .into(),
            ));
        }
        Ok(self.available_tools(available))
    }

    pub(crate) fn available_tools(&self, available: &[Arc<dyn Tool>]) -> Vec<Arc<dyn Tool>> {
        available
            .iter()
            .filter(|tool| {
                self.tools
                    .as_ref()
                    .is_none_or(|names| names.iter().any(|name| name == tool.name()))
            })
            .cloned()
            .collect()
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn validate_name(name: &str) -> Result<(), AshError> {
    if name.is_empty()
        || !name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
    {
        return Err(AshError::Config(
            format!("invalid profile name: {name}").into(),
        ));
    }
    Ok(())
}

fn parse_tools(value: &str) -> Result<Vec<String>, AshError> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    parse_names(value.split(',').map(str::to_owned).collect(), "tools")
}

fn parse_names(names: Vec<String>, field: &str) -> Result<Vec<String>, AshError> {
    let mut seen = HashSet::new();
    names
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| seen.insert(name.clone()))
        .map(|name| {
            if name.is_empty() {
                Err(AshError::Config(
                    format!("profile {field} contains an empty entry").into(),
                ))
            } else {
                Ok(name)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Agent, AgentConfig};
    use ash_core::{define_tool, EffectiveContext, ModelId};

    #[test]
    fn invalid_metadata_preserves_the_yaml_error_and_profile_name() {
        use std::error::Error;
        let error = Profile::parse("test", "---\ndescription: [\n---\nbody").unwrap_err();
        assert!(error.to_string().contains("invalid profile test"));
        assert!(error
            .source()
            .unwrap()
            .source()
            .unwrap()
            .is::<serde_yaml::Error>());
    }

    #[test]
    fn loads_embedded_profiles_without_a_source_directory() {
        let profiles = ["default", "explore", "review"].map(|name| Profile::builtin(name).unwrap());
        assert_eq!(
            profiles.iter().map(Profile::name).collect::<Vec<_>>(),
            ["default", "explore", "review"]
        );
        assert!(profiles
            .iter()
            .all(|profile| !profile.instructions().is_empty()));
        assert_eq!(profiles[0].tools, None);
        assert_eq!(profiles[1].tools, profiles[2].tools);
        assert!(profiles.iter().all(Profile::strict_tools));
    }

    #[test]
    fn parsed_and_builtin_profiles_select_tools_strictly() {
        let parsed =
            Profile::parse("test", "---\ndescription: test\ntools: read\n---\nbody").unwrap();
        assert!(parsed.strict_tools());
        assert_eq!(parsed.tools(), Some(["read".to_string()].as_slice()));
        assert!(
            !Profile::legacy("test", "---\ndescription: test\ntools: read\n---\nbody")
                .unwrap()
                .strict_tools()
        );
        for name in ["bot", "default", "explore", "review"] {
            assert!(Profile::builtin(name).unwrap().strict_tools(), "{name}");
        }
    }

    #[test]
    fn parses_tool_strings_without_confusing_empty_and_missing() {
        let parse = |tools: &str| {
            Profile::parse(
                "test",
                &format!("---\ndescription: test\n{tools}\n---\nbody"),
            )
            .unwrap()
        };
        assert_eq!(parse("").tools, None);
        assert_eq!(parse("tools: ''").tools, Some(Vec::new()));
        assert_eq!(
            parse("tools: 'read, bash, read'").tools,
            Some(vec!["read".into(), "bash".into()])
        );
    }

    #[test]
    fn rejects_invalid_metadata_names_and_empty_instructions() {
        for markdown in [
            "---\ntools: read\n---\nbody",
            "---\ndescription: ''\n---\nbody",
            "---\ndescription: test\n---\n",
            "---\ndescription: test\nmodel: x\n---\nbody",
            "---\ndescription: test\ntools: [read]\n---\nbody",
            "---\ndescription: test\ntools: 'read,,bash'\n---\nbody",
        ] {
            assert!(Profile::parse("test", markdown).is_err(), "{markdown}");
        }
        assert!(Profile::parse("../review", "---\ndescription: test\n---\nbody").is_err());
        assert!(Profile::builtin("defualt").is_err());
        assert!(Profile::builtin("").is_err());
    }

    #[test]
    fn validates_tools_when_the_complete_catalog_is_available() {
        let profile =
            Profile::parse("test", "---\ndescription: test\ntools: missing\n---\nbody").unwrap();
        let agent = Agent::new(
            ModelId::new("test"),
            vec![define_tool("read", "read", |_, ()| async { Ok("ok") }).unwrap()],
        );
        let agent = agent
            .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
            .unwrap();
        let mut capabilities = crate::capabilities::Capabilities::new(&agent);
        let error = capabilities
            .refresh(&agent, vec![], &EffectiveContext::default())
            .unwrap_err();
        assert!(
            matches!(error, AshError::Config(message) if message.to_string().contains("missing"))
        );
    }

    #[test]
    fn resource_lists_distinguish_defaults_from_empty_and_deduplicate_names() {
        let parse = |fields: &str| {
            Profile::parse(
                "test",
                &format!("---\ndescription: test\n{fields}\n---\nbody"),
            )
            .unwrap()
        };
        let default = parse("");
        assert!(default.skills().is_none());
        assert!(default.mcp_servers().is_none());
        let empty = parse("skills: []\nmcp_servers: []");
        assert_eq!(empty.skills(), Some([].as_slice()));
        assert_eq!(empty.mcp_servers(), Some([].as_slice()));
        let selected =
            parse("skills: [review, review, ' release ']\nmcp_servers: [github, github]");
        assert_eq!(selected.skills().unwrap(), ["review", "release"]);
        assert_eq!(selected.mcp_servers().unwrap(), ["github"]);
    }

    #[test]
    fn resource_lists_reject_empty_names() {
        for field in ["skills", "mcp_servers"] {
            let markdown = format!("---\ndescription: test\n{field}: [' ']\n---\nbody");
            assert!(Profile::parse("test", &markdown).is_err());
        }
    }

    #[test]
    fn legacy_profile_snapshots_keep_default_resource_selection() {
        let legacy = serde_json::json!({
            "name": "review",
            "description": "Review",
            "instructions": "Check correctness",
            "tools": ["read"]
        });
        let profile: Profile = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!profile.strict_tools());
        assert!(profile.skills().is_none());
        assert!(profile.mcp_servers().is_none());
        assert_eq!(serde_json::to_value(&profile).unwrap(), legacy);
    }

    #[test]
    fn new_profiles_serialize_the_strict_marker() {
        let profile =
            Profile::parse("test", "---\ndescription: test\ntools: read\n---\nbody").unwrap();
        let encoded = serde_json::to_value(&profile).unwrap();
        assert_eq!(encoded["strict_tools"], true);
        assert_eq!(serde_json::from_value::<Profile>(encoded).unwrap(), profile);
    }

    #[test]
    fn bot_profile_selects_coordination_and_no_default_extensions() {
        let profile = Profile::builtin("bot").unwrap();
        assert_eq!(profile.name(), "bot");
        let tools = profile.tools.as_ref().unwrap();
        for included in [
            "spawn_agent",
            "followup_task",
            "send_message",
            "list_agents",
            "interrupt_agent",
            "bot_reply",
        ] {
            assert!(tools.iter().any(|name| name == included), "{included}");
        }
        for excluded in ["bash", "edit", "write", "wait_agent", "skill"] {
            assert!(!tools.iter().any(|name| name == excluded));
        }
        assert_eq!(profile.skills(), Some([].as_slice()));
        assert_eq!(profile.mcp_servers(), Some([].as_slice()));
        let encoded = serde_json::to_string(&profile).unwrap();
        assert_eq!(serde_json::from_str::<Profile>(&encoded).unwrap(), profile);
    }

    #[test]
    fn explore_and_review_profiles_include_local_and_collaboration_tools() {
        for name in ["explore", "review"] {
            let profile = Profile::builtin(name).unwrap();
            let tools = profile.tools().unwrap();
            for included in [
                "read",
                "glob",
                "grep",
                "bash",
                "webfetch",
                "send_message",
                "wait_agent",
                "list_agents",
                "spawn_agent",
                "followup_task",
                "interrupt_agent",
            ] {
                assert!(
                    tools.iter().any(|tool| tool == included),
                    "{name}: {included}"
                );
            }
            assert!(!tools.iter().any(|tool| tool == "skill"));
        }
    }

    #[test]
    fn public_configuration_validation_normalizes_resources_and_forces_strict_tools() {
        let profile: Profile = serde_json::from_value(serde_json::json!({
            "name": "reader",
            "description": "  Read files  ",
            "instructions": "instructions",
            "tools": [" read ", "read", "write"],
            "skills": [" demo ", "demo"],
            "mcp_servers": [" github ", "github"]
        }))
        .unwrap();
        let profile = profile.validate_configuration().unwrap();
        assert_eq!(profile.description, "Read files");
        assert_eq!(
            profile.tools(),
            Some(["read".into(), "write".into()].as_slice())
        );
        assert_eq!(profile.skills(), Some(["demo".into()].as_slice()));
        assert_eq!(profile.mcp_servers(), Some(["github".into()].as_slice()));
        assert!(profile.strict_tools());
    }

    #[test]
    fn public_configuration_validation_rejects_invalid_fields() {
        for value in [
            serde_json::json!({"name":"", "description":"d", "instructions":"i"}),
            serde_json::json!({"name":"Bad", "description":"d", "instructions":"i"}),
            serde_json::json!({"name":"valid", "description":" ", "instructions":"i"}),
            serde_json::json!({"name":"valid", "description":"d", "instructions":"\n"}),
            serde_json::json!({"name":"valid", "description":"d", "instructions":"i", "tools":[" "]}),
        ] {
            let profile: Profile = serde_json::from_value(value).unwrap();
            assert!(profile.validate_configuration().is_err());
        }
    }

    #[test]
    fn serialized_profile_retains_its_definition() {
        let profile = Profile::builtin("review").unwrap();
        let encoded = serde_json::to_string(&profile).unwrap();
        assert_eq!(serde_json::from_str::<Profile>(&encoded).unwrap(), profile);
    }
}
