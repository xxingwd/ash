use std::sync::Arc;

use ash_core::{AshError, ModelId, Tool};

use crate::{Profile, PromptContext};

/// Durable session choices. Installed tools and loaded skills are runtime state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    pub profile: Option<Profile>,
    system_prompt: Option<String>,
    pub model: ModelId,
}

pub const DEFAULT_MAX_CONTEXT_TOKENS: usize = 1_000_000;

/// Fixed definition assembled for an execution. Mutable capabilities belong to Runner.
#[derive(Clone)]
pub struct Agent {
    pub(crate) catalog: Vec<Arc<dyn Tool>>,
    pub(crate) extensions: Vec<Arc<dyn ash_core::Extension>>,
    pub(crate) config: AgentConfig,
    prompt_context: Option<Arc<PromptContext>>,
    max_context_tokens: usize,
}

impl AgentConfig {
    pub fn new(model: ModelId, profile: Option<Profile>, system_prompt: Option<String>) -> Self {
        Self {
            model,
            profile,
            system_prompt,
        }
    }
}

impl Agent {
    #[must_use]
    pub fn new(model: impl Into<ModelId>, tools: Vec<Arc<dyn Tool>>) -> Self {
        Self {
            catalog: tools,
            extensions: Vec::new(),
            config: AgentConfig::new(model.into(), None, None),
            prompt_context: None,
            max_context_tokens: DEFAULT_MAX_CONTEXT_TOKENS,
        }
    }

    /// Set the working environment. Context sources are assembled with `with_extensions`.
    pub fn with_prompt_context(mut self, context: PromptContext) -> Self {
        self.prompt_context = Some(Arc::new(context));
        self
    }

    pub fn config(&self) -> AgentConfig {
        self.config.clone()
    }

    /// Apply session configuration and refresh the environment snapshot. Rules are observed by Runner.
    /// Tool names are validated during preparation, after all extensions provide their catalogs.
    /// This performs synchronous filesystem IO; async runtimes use blocking workers.
    pub fn configure(mut self, config: &AgentConfig) -> Result<Self, AshError> {
        self.config = config.clone();
        self.prompt_context = self
            .prompt_context
            .as_ref()
            .map(|context| context.reload().map(Arc::new))
            .transpose()?;
        Ok(self)
    }

    /// Set the complete source list, independently of the prompt environment.
    pub fn with_extensions(mut self, extensions: Vec<Arc<dyn ash_core::Extension>>) -> Self {
        self.extensions = extensions;
        self
    }

    pub(crate) fn working_directory(&self) -> std::path::PathBuf {
        self.prompt_context
            .as_ref()
            .map(|context| context.working_directory().to_path_buf())
            .unwrap_or_default()
    }

    #[must_use]
    pub const fn with_max_context_tokens(mut self, max_context_tokens: usize) -> Self {
        self.max_context_tokens = max_context_tokens;
        self
    }

    #[cfg(test)]
    pub(crate) fn system_prompt(&self) -> Option<String> {
        let sections = self
            .config
            .system_prompt
            .as_deref()
            .into_iter()
            .chain(self.config.profile.iter().map(Profile::instructions))
            .collect::<Vec<_>>();
        (!sections.is_empty()).then(|| sections.join("\n\n"))
    }

    pub(crate) fn sources(&self) -> Vec<Arc<dyn ash_core::Extension>> {
        let mut sources: Vec<Arc<dyn ash_core::Extension>> = vec![
            Arc::new(crate::prompt::PromptInstructions {
                source: "core",
                text: self.config.system_prompt.clone(),
            }),
            Arc::new(crate::prompt::PromptInstructions {
                source: "profile",
                text: self
                    .config
                    .profile
                    .as_ref()
                    .map(|profile| profile.instructions().to_owned()),
            }),
        ];
        if let Some(context) = &self.prompt_context {
            sources.push(context.clone());
        }
        sources.extend(self.extensions.iter().cloned());
        sources
    }

    #[must_use]
    pub const fn model(&self) -> &ModelId {
        &self.config.model
    }

    #[must_use]
    pub const fn max_context_tokens(&self) -> usize {
        self.max_context_tokens
    }
}

#[cfg(test)]
mod tests {
    use ash_core::define_tool;

    use super::*;

    #[test]
    fn configuration_requires_resolved_model_and_context_budget() {
        let config =
            serde_json::to_value(Agent::new(ModelId::new("test"), Vec::new()).config()).unwrap();
        let mut missing = config.clone();
        missing.as_object_mut().unwrap().remove("model");
        assert!(serde_json::from_value::<AgentConfig>(missing).is_err());
    }

    #[tokio::test]
    async fn preparation_propagates_agents_read_errors() {
        let directory = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        std::fs::write(&path, "original rule").unwrap();
        let base = Agent::new(ModelId::new("test"), Vec::new())
            .with_prompt_context(PromptContext::load(directory.path()).unwrap())
            .with_extensions(vec![Arc::new(crate::Instructions::new(Some(
                global.path().into(),
            )))]);
        // A reload would now fail with invalid UTF-8.
        std::fs::write(&path, [0xff]).unwrap();
        let configured = base.clone().configure(&base.config()).unwrap();
        assert!(crate::extension::test_context(&configured).await.is_err());
    }

    #[tokio::test]
    async fn prompt_environment_preserves_explicit_sources_in_either_assembly_order() {
        let directory = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        std::fs::write(global.path().join("AGENTS.md"), "explicit global rules").unwrap();
        std::fs::write(directory.path().join("AGENTS.md"), "cwd rules").unwrap();
        let environment = PromptContext::load(directory.path()).unwrap();
        let source: Arc<dyn ash_core::Extension> =
            Arc::new(crate::Instructions::new(Some(global.path().into())));
        let base = Agent::new(ModelId::new("test"), Vec::new());
        let environment_only = base.clone().with_prompt_context(environment.clone());
        assert!(crate::extension::test_context(&environment_only)
            .await
            .unwrap()
            .contains("<environment_context>"));
        for agent in [
            environment_only.with_extensions(vec![source.clone()]),
            base.with_extensions(vec![source.clone()])
                .with_prompt_context(environment),
        ] {
            let context = crate::extension::test_context(&agent).await.unwrap();
            assert!(context.contains("explicit global rules"));
            assert!(context.contains("cwd rules"));
            assert!(context.contains("<environment_context>"));
        }
    }

    #[tokio::test]
    async fn configuration_keeps_fixed_prompt_and_preparation_refreshes_rules() {
        let old = tempfile::tempdir().unwrap();
        let current = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        std::fs::write(old.path().join("AGENTS.md"), "old rule").unwrap();
        std::fs::write(current.path().join("AGENTS.md"), "current rule").unwrap();
        std::fs::write(global.path().join("AGENTS.md"), "old global rule").unwrap();
        let original = Agent::new(ModelId::new("test"), Vec::new())
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                None,
                Some("fixed instructions".into()),
            ))
            .unwrap()
            .with_prompt_context(PromptContext::load(old.path()).unwrap())
            .with_extensions(vec![Arc::new(crate::Instructions::new(Some(
                global.path().into(),
            )))]);
        let snapshot = original.config();
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(json.get("observed_instructions").is_none());
        assert!(json.get("tools").is_none());
        assert!(json.get("prompt_context").is_none());
        std::fs::write(global.path().join("AGENTS.md"), "current global rule").unwrap();
        let current = Agent::new(ModelId::new("test"), Vec::new())
            .with_prompt_context(PromptContext::load(current.path()).unwrap())
            .with_extensions(vec![Arc::new(crate::Instructions::new(Some(
                global.path().into(),
            )))]);
        let restored = current.configure(&snapshot).unwrap();
        let prompt = format!(
            "{}\n{}",
            restored.system_prompt().unwrap(),
            crate::extension::test_context(&restored).await.unwrap()
        );
        assert!(!restored.system_prompt().unwrap().contains("current rule"));
        assert!(prompt.contains("fixed instructions"));
        assert!(prompt.contains("current global rule"));
        assert!(!prompt.contains("old global rule"));
        assert!(prompt.contains("current rule"));
        assert!(!prompt.contains("old rule"));
        assert!(!prompt.contains(old.path().to_str().unwrap()));
    }

    #[test]
    fn configuration_selects_profile_tools_before_module_installation() {
        let profile = Profile::parse(
            "test",
            "---\ndescription: test\ntools: read\n---\nfixed role",
        )
        .unwrap();
        let catalog = vec![
            named_tool("read", "read"),
            named_tool("write", "write"),
            named_tool("skill", "skill"),
        ];
        let snapshot = AgentConfig::new(ModelId::new("test"), Some(profile), None);
        let current = Agent::new(ModelId::new("test"), catalog);
        let restored = current.configure(&snapshot).unwrap();
        let selected = crate::capabilities::Capabilities::new(&restored);
        let names = selected
            .selected_tools()
            .map(|tool| tool.name())
            .collect::<Vec<_>>();
        assert_eq!(names, ["read"]);
        assert!(!restored
            .system_prompt()
            .unwrap()
            .contains("current skill instructions"));
    }

    #[test]
    fn configuration_does_not_include_runtime_skill_tools() {
        let profile = Profile::legacy(
            "review",
            "---\ndescription: review\ntools: read\n---\nreview",
        )
        .unwrap();
        let agent = Agent::new(
            ModelId::new("test"),
            vec![named_tool("read", "read"), named_tool("write", "write")],
        )
        .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
        .unwrap();
        let snapshot = agent.config();
        let mut capabilities = crate::capabilities::Capabilities::new(&agent);
        capabilities
            .apply_output(
                &agent,
                &ash_core::ToolOutput {
                    effects: vec![ash_core::ToolEffect::SkillLoaded {
                        name: "example".into(),
                        tools: vec!["write".into()],
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(capabilities.selected_tools().count(), 2);
        assert_eq!(
            crate::capabilities::Capabilities::new(&agent)
                .selected_tools()
                .count(),
            1
        );

        let restored = agent.configure(&snapshot).unwrap();
        assert_eq!(
            crate::capabilities::Capabilities::new(&restored)
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read"]
        );
    }

    #[test]
    fn absent_tools_cannot_return_through_capability_outputs_or_configuration() {
        let worker = Agent::new(ModelId::new("test"), vec![named_tool("read", "read")]);
        let snapshot = worker.config();
        let mut capabilities = crate::capabilities::Capabilities::new(&worker);
        let output = ash_core::ToolOutput {
            effects: vec![ash_core::ToolEffect::SkillLoaded {
                name: "example".into(),
                tools: vec!["agent".into()],
            }],
            ..ash_core::ToolOutput::from("skill requests agent creation")
        };
        assert!(capabilities.apply_output(&worker, &output).is_err());
        assert_eq!(
            crate::capabilities::Capabilities::new(&worker)
                .selected_tools()
                .count(),
            1
        );
        assert_eq!(
            crate::capabilities::Capabilities::new(&worker.configure(&snapshot).unwrap())
                .selected_tools()
                .count(),
            1
        );
    }

    fn named_tool(name: &str, description: &str) -> Arc<dyn Tool> {
        define_tool(name, description, |_, ()| async { Ok("ok") }).unwrap()
    }

    #[test]
    fn capability_validation_does_not_install_tools_and_rejects_partial_additions() {
        let agent = Agent::new(ModelId::new("test"), vec![named_tool("read", "read")])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::legacy("empty", "---\ndescription: empty\ntools: ''\n---\nno tools")
                        .unwrap(),
                ),
                None,
            ))
            .unwrap();
        let mut capabilities = crate::capabilities::Capabilities::new(&agent);
        let mut output = ash_core::ToolOutput {
            effects: vec![ash_core::ToolEffect::SkillLoaded {
                name: "example".into(),
                tools: vec!["read".into()],
            }],
            ..Default::default()
        };
        capabilities.validate_output(&agent, &output).unwrap();
        assert!(capabilities.selected_tools().next().is_none());

        let ash_core::ToolEffect::SkillLoaded { tools, .. } = &mut output.effects[0];
        tools.push("missing".into());
        let error = capabilities.validate_output(&agent, &output).unwrap_err();
        assert_eq!(
            error.to_string(),
            capabilities
                .apply_output(&agent, &output)
                .unwrap_err()
                .to_string()
        );
        assert!(capabilities.selected_tools().next().is_none());

        let ash_core::ToolEffect::SkillLoaded { tools, .. } = &mut output.effects[0];
        tools.pop();
        capabilities.apply_output(&agent, &output).unwrap();
        assert_eq!(capabilities.selected_tools().next().unwrap().name(), "read");
    }

    #[test]
    fn strict_skill_effects_cannot_install_unlisted_tools() {
        let agent = Agent::new(ModelId::new("test"), vec![named_tool("read", "read")])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::parse("empty", "---\ndescription: empty\ntools: ''\n---\nno tools")
                        .unwrap(),
                ),
                None,
            ))
            .unwrap();
        let mut capabilities = crate::capabilities::Capabilities::new(&agent);
        let output = ash_core::ToolOutput {
            effects: vec![ash_core::ToolEffect::SkillLoaded {
                name: "example".into(),
                tools: vec!["read".into()],
            }],
            ..Default::default()
        };
        let error = capabilities.validate_output(&agent, &output).unwrap_err();
        assert!(error.to_string().contains("read"));
        assert!(capabilities.selected_tools().next().is_none());
        assert!(capabilities.apply_output(&agent, &output).is_err());
        assert!(capabilities.selected_tools().next().is_none());
    }

    #[test]
    fn profile_selection_is_independent_between_definitions() {
        let base = Agent::new(
            ash_core::ModelId::new("model"),
            vec![named_tool("read", "read"), named_tool("write", "write")],
        );
        let profile = Profile::parse(
            "inspect",
            "---\ndescription: Inspect\ntools: read\n---\ninspect rules",
        )
        .unwrap();
        let inspect = base
            .clone()
            .configure(&AgentConfig::new(
                ModelId::new("model"),
                Some(profile),
                None,
            ))
            .unwrap();
        let default = base
            .configure(&AgentConfig::new(
                ModelId::new("model"),
                Some(Profile::builtin("default").unwrap()),
                None,
            ))
            .unwrap();
        assert_eq!(
            crate::capabilities::Capabilities::new(&inspect)
                .selected_tools()
                .count(),
            1
        );
        assert_eq!(inspect.system_prompt().as_deref(), Some("inspect rules"));
        assert_eq!(
            crate::capabilities::Capabilities::new(&default)
                .selected_tools()
                .count(),
            2
        );
        assert!(!default.system_prompt().unwrap().contains("inspect rules"));
    }

    #[test]
    fn profile_changes_resolve_the_full_catalog() {
        let restricted = Profile::parse(
            "inspect",
            "---\ndescription: Inspect\ntools: read\n---\ninspect",
        )
        .unwrap();
        let agent = Agent::new(
            ModelId::new("test"),
            vec![named_tool("read", "new"), named_tool("write", "write")],
        )
        .configure(&AgentConfig::new(
            ModelId::new("test"),
            Some(restricted.clone()),
            None,
        ))
        .unwrap()
        .configure(&AgentConfig::new(
            ModelId::new("test"),
            Some(Profile::builtin("default").unwrap()),
            None,
        ))
        .unwrap();
        assert_eq!(
            crate::capabilities::Capabilities::new(&agent)
                .selected_tools()
                .count(),
            2
        );
        assert_eq!(
            crate::capabilities::Capabilities::new(&agent)
                .selected_tools()
                .next()
                .unwrap()
                .description(),
            "new"
        );
        let agent = agent
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(restricted),
                None,
            ))
            .unwrap();
        assert_eq!(
            crate::capabilities::Capabilities::new(&agent)
                .selected_tools()
                .count(),
            1
        );
        assert_eq!(
            crate::capabilities::Capabilities::new(&agent)
                .selected_tools()
                .next()
                .unwrap()
                .description(),
            "new"
        );
    }
}
