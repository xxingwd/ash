use std::{sync::Arc, time::Duration};

use ash_core::{AshError, ModelId, Tool, ToolDefinition, ToolError};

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
pub(crate) const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_mins(2);
pub const COMPACTION_TRIGGER_PERCENT: usize = 80;

/// Assembled behavior for one session, including its current runtime tools.
#[derive(Clone)]
pub struct Agent {
    catalog: Vec<Arc<dyn Tool>>,
    system_prompt: Option<String>,
    profile: Option<Profile>,
    prompt_context: Option<Arc<PromptContext>>,
    tools: Vec<String>,
    model: ModelId,
    max_context_tokens: usize,
    tool_timeout: Duration,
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
        let tools = deduplicate_tools(tools);
        Self {
            catalog: tools.clone(),
            system_prompt: None,
            profile: None,
            prompt_context: None,
            tools: tools.iter().map(|tool| tool.name().to_string()).collect(),
            model: model.into(),
            max_context_tokens: DEFAULT_MAX_CONTEXT_TOKENS,
            tool_timeout: DEFAULT_TOOL_TIMEOUT,
        }
    }

    #[must_use]
    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.system_prompt = Some(prompt.into());
        self
    }

    pub fn with_profile(mut self, profile: Profile) -> Result<Self, AshError> {
        self.tools = profile
            .select_tools(&self.catalog)?
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        self.profile = Some(profile);
        Ok(self)
    }

    pub fn with_prompt_context(mut self, context: PromptContext) -> Self {
        self.prompt_context = Some(Arc::new(context));
        self
    }

    pub fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }

    pub fn config(&self) -> AgentConfig {
        AgentConfig {
            profile: self.profile.clone(),
            system_prompt: self.system_prompt.clone(),
            model: self.model.clone(),
        }
    }

    /// Apply session configuration and refresh environment and repository instructions.
    /// This performs synchronous filesystem IO; async runtimes use blocking workers.
    pub fn configure(mut self, config: &AgentConfig) -> Result<Self, AshError> {
        self.system_prompt = config.system_prompt.clone();
        self.tools = match &config.profile {
            Some(profile) => profile
                .select_tools(&self.catalog)?
                .iter()
                .map(|tool| tool.name().to_string())
                .collect(),
            None => self
                .catalog
                .iter()
                .map(|tool| tool.name().to_string())
                .collect(),
        };
        self.profile = config.profile.clone();
        self.model = config.model.clone();
        self.prompt_context = self
            .prompt_context
            .as_ref()
            .map(|context| context.reload().map(Arc::new))
            .transpose()?;
        Ok(self)
    }

    fn capability_tool(&self, name: &str) -> Result<&Arc<dyn Tool>, ToolError> {
        self.catalog
            .iter()
            .find(|tool| tool.name() == name)
            .ok_or_else(|| ToolError::Execution(format!("unregistered capability tool: {name}")))
    }

    pub(crate) fn validate_output(&self, output: &ash_core::ToolOutput) -> Result<(), ToolError> {
        output
            .installed_tools
            .iter()
            .try_for_each(|name| self.capability_tool(name).map(|_| ()))
    }

    pub(crate) fn apply_output(&mut self, output: &ash_core::ToolOutput) -> Result<(), ToolError> {
        let additions = output
            .installed_tools
            .iter()
            .map(|name| self.capability_tool(name).cloned())
            .collect::<Result<Vec<_>, _>>()?;
        for tool in additions {
            if !self.tools.iter().any(|installed| installed == tool.name()) {
                self.tools.push(tool.name().to_string());
            }
        }
        Ok(())
    }

    pub(crate) fn apply_items(&mut self, items: &[ash_core::Item]) -> Result<(), ToolError> {
        for call in items.iter().filter_map(ash_core::Item::tool_call) {
            if let Ok(output) = &call.result {
                self.apply_output(output)?;
            }
        }
        Ok(())
    }

    pub fn installing_tools(
        mut self,
        tools: impl IntoIterator<Item = Arc<dyn Tool>>,
    ) -> Result<Self, ToolError> {
        let incoming = tools.into_iter().collect::<Vec<_>>();
        let mut names = self
            .tools
            .iter()
            .map(String::as_str)
            .collect::<std::collections::HashSet<_>>();
        for tool in &incoming {
            if !names.insert(tool.name()) {
                return Err(ToolError::Execution(format!(
                    "tool already installed: {}",
                    tool.name()
                )));
            }
        }
        for tool in &incoming {
            if let Some(existing) = self
                .catalog
                .iter()
                .find(|existing| existing.name() == tool.name())
            {
                if !Arc::ptr_eq(existing, tool) {
                    return Err(ToolError::Execution(format!(
                        "conflicting tool implementation: {}",
                        tool.name()
                    )));
                }
            } else {
                self.catalog.push(tool.clone());
            }
        }
        self.tools
            .extend(incoming.iter().map(|tool| tool.name().to_string()));
        Ok(self)
    }

    #[must_use]
    pub fn with_model(mut self, model: impl Into<ModelId>) -> Self {
        self.model = model.into();
        self
    }

    #[must_use]
    pub const fn with_max_context_tokens(mut self, max_context_tokens: usize) -> Self {
        self.max_context_tokens = max_context_tokens;
        self
    }

    #[must_use]
    pub const fn with_tool_timeout(mut self, timeout: Duration) -> Self {
        self.tool_timeout = timeout;
        self
    }

    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        let tools = deduplicate_tools(tools);
        self.tools = tools.iter().map(|tool| tool.name().to_string()).collect();
        for tool in tools {
            upsert_tool(&mut self.catalog, tool);
        }
        self
    }

    /// Add tools by name. A later tool replaces an existing tool with the same
    /// name in place, so the model and executor always share one definition.
    #[must_use]
    pub fn pushing_tools(mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Self {
        for tool in tools {
            if !self.tools.iter().any(|name| name == tool.name()) {
                self.tools.push(tool.name().to_string());
            }
            upsert_tool(&mut self.catalog, tool);
        }
        self
    }

    #[must_use]
    pub fn without_tools(mut self, names: &[&str]) -> Self {
        self.tools.retain(|name| !names.contains(&name.as_str()));
        self
    }

    pub fn restrict_tools(mut self, names: &[&str]) -> Self {
        self.tools.retain(|name| !names.contains(&name.as_str()));
        self.catalog.retain(|tool| !names.contains(&tool.name()));
        self
    }

    #[must_use]
    pub fn system_prompt(&self) -> Option<String> {
        let explicit = self
            .system_prompt
            .as_deref()
            .into_iter()
            .chain(self.profile.as_ref().map(Profile::instructions));
        let environment = self
            .prompt_context
            .as_ref()
            .map(|context| context.environment());
        let tools = self.tools().filter_map(|tool| tool.instructions());
        let sections = explicit
            .chain(environment)
            .chain(tools)
            .map(str::trim)
            .filter(|section| !section.is_empty())
            .map(str::to_owned)
            .chain(
                self.prompt_context
                    .iter()
                    .flat_map(|context| context.instructions()),
            )
            .collect::<Vec<_>>();
        (!sections.is_empty()).then(|| sections.join("\n\n"))
    }

    pub fn tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.tools.iter().filter_map(|name| {
            let tool = self.catalog.iter().find(|tool| tool.name() == name);
            debug_assert!(
                tool.is_some(),
                "installed tool missing from catalog: {name}"
            );
            tool
        })
    }

    #[must_use]
    pub const fn model(&self) -> &ModelId {
        &self.model
    }

    #[must_use]
    pub const fn max_context_tokens(&self) -> usize {
        self.max_context_tokens
    }

    #[must_use]
    pub const fn tool_timeout(&self) -> Duration {
        self.tool_timeout
    }

    pub(crate) fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.tools().map(|tool| tool.definition()).collect()
    }
}

fn deduplicate_tools(tools: Vec<Arc<dyn Tool>>) -> Vec<Arc<dyn Tool>> {
    tools.into_iter().fold(Vec::new(), |mut unique, tool| {
        upsert_tool(&mut unique, tool);
        unique
    })
}

fn upsert_tool(tools: &mut Vec<Arc<dyn Tool>>, tool: Arc<dyn Tool>) {
    if let Some(existing) = tools
        .iter_mut()
        .find(|existing| existing.name() == tool.name())
    {
        *existing = tool;
    } else {
        tools.push(tool);
    }
}

#[cfg(test)]
mod tests {
    use ash_core::{define_tool, with_tool_instructions};

    use super::*;

    #[test]
    fn configuration_requires_resolved_model_and_context_budget() {
        let config =
            serde_json::to_value(Agent::new(ModelId::new("test"), Vec::new()).config()).unwrap();
        let mut missing = config.clone();
        missing.as_object_mut().unwrap().remove("model");
        assert!(serde_json::from_value::<AgentConfig>(missing).is_err());
    }

    #[test]
    fn configuration_propagates_repository_reload_errors() {
        let directory = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let path = directory.path().join("AGENTS.md");
        std::fs::write(&path, "original rule").unwrap();
        let base = Agent::new(ModelId::new("test"), Vec::new()).with_prompt_context(
            PromptContext::load_from(directory.path(), global.path()).unwrap(),
        );
        // A reload would now fail with invalid UTF-8.
        std::fs::write(&path, [0xff]).unwrap();
        assert!(base.clone().configure(&base.config()).is_err());
    }

    #[test]
    fn configuration_keeps_fixed_prompt_but_refreshes_environment_and_rules() {
        let old = tempfile::tempdir().unwrap();
        let current = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        std::fs::write(old.path().join("AGENTS.md"), "old rule").unwrap();
        std::fs::write(current.path().join("AGENTS.md"), "current rule").unwrap();
        std::fs::write(global.path().join("AGENTS.md"), "old global rule").unwrap();
        let original = Agent::new(ModelId::new("test"), Vec::new())
            .with_system_prompt("fixed instructions")
            .with_prompt_context(PromptContext::load_from(old.path(), global.path()).unwrap());
        let snapshot = original.config();
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(json.get("observed_instructions").is_none());
        assert!(json.get("tools").is_none());
        assert!(json.get("prompt_context").is_none());
        std::fs::write(global.path().join("AGENTS.md"), "current global rule").unwrap();
        let current = Agent::new(ModelId::new("test"), Vec::new())
            .with_prompt_context(PromptContext::load_from(current.path(), global.path()).unwrap());
        let restored = current.configure(&snapshot).unwrap();
        let prompt = restored.system_prompt().unwrap();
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
        let snapshot = Agent::new(ModelId::new("test"), catalog.clone())
            .with_profile(profile)
            .unwrap()
            .config();
        let current =
            Agent::new(ModelId::new("test"), catalog).pushing_tools([with_tool_instructions(
                named_tool("skill", "skill"),
                "current skill instructions",
            )]);
        let restored = current.configure(&snapshot).unwrap();
        let names = restored.tools().map(|tool| tool.name()).collect::<Vec<_>>();
        assert_eq!(names, ["read"]);
        assert!(!restored
            .system_prompt()
            .unwrap()
            .contains("current skill instructions"));
    }

    #[test]
    fn configuration_does_not_include_runtime_skill_tools() {
        let profile = Profile::parse(
            "review",
            "---\ndescription: review\ntools: read\n---\nreview",
        )
        .unwrap();
        let mut agent = Agent::new(
            ModelId::new("test"),
            vec![named_tool("read", "read"), named_tool("write", "write")],
        )
        .with_profile(profile)
        .unwrap()
        .installing_tools([named_tool("runtime", "runtime")])
        .unwrap();
        let snapshot = agent.config();
        agent
            .apply_output(&ash_core::ToolOutput {
                installed_tools: vec!["write".into()],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(agent.tools().count(), 3);

        let restored = agent.configure(&snapshot).unwrap();
        assert_eq!(
            restored.tools().map(|tool| tool.name()).collect::<Vec<_>>(),
            ["read"]
        );
    }

    #[test]
    fn restricted_tools_cannot_return_through_capability_outputs_or_configuration() {
        let base = Agent::new(
            ModelId::new("test"),
            vec![named_tool("read", "read"), named_tool("agent", "create")],
        );
        let snapshot = base.config();
        let mut worker = base.restrict_tools(&["agent"]);
        let output = ash_core::ToolOutput {
            installed_tools: vec!["agent".into()],
            ..ash_core::ToolOutput::from("skill requests agent creation")
        };
        assert!(worker.apply_output(&output).is_err());
        assert_eq!(worker.tools().count(), 1);
        assert_eq!(worker.configure(&snapshot).unwrap().tools().count(), 1);
    }

    fn named_tool(name: &str, description: &str) -> Arc<dyn Tool> {
        define_tool(name, description, |_, ()| async { Ok("ok") }).unwrap()
    }

    #[test]
    fn capability_validation_does_not_install_tools_and_rejects_partial_additions() {
        let mut agent = Agent::new(ModelId::new("test"), vec![named_tool("read", "read")])
            .without_tools(&["read"]);
        let mut output = ash_core::ToolOutput {
            installed_tools: vec!["read".into()],
            ..Default::default()
        };
        agent.validate_output(&output).unwrap();
        assert!(agent.tools().next().is_none());

        output.installed_tools.push("missing".into());
        let error = agent.validate_output(&output).unwrap_err();
        assert_eq!(
            error.to_string(),
            agent.apply_output(&output).unwrap_err().to_string()
        );
        assert!(agent.tools().next().is_none());

        output.installed_tools.pop();
        agent.apply_output(&output).unwrap();
        assert_eq!(agent.tools().next().unwrap().name(), "read");
    }

    #[test]
    fn later_duplicate_tools_replace_the_existing_definition_in_place() {
        let agent = Agent::new(
            ModelId::new("model"),
            vec![named_tool("read", "old"), named_tool("bash", "bash")],
        )
        .pushing_tools([named_tool("read", "new")]);

        assert_eq!(agent.tools().count(), 2);
        assert_eq!(agent.tools().next().unwrap().name(), "read");
        assert_eq!(agent.tools().next().unwrap().description(), "new");
        assert_eq!(agent.tools().nth(1).unwrap().name(), "bash");
    }

    #[test]
    fn tool_instructions_follow_installation_replacement_and_removal() {
        let base =
            Agent::new(ash_core::ModelId::new("model"), Vec::new()).with_system_prompt("explicit");
        let installed = base
            .clone()
            .installing_tools([
                with_tool_instructions(named_tool("first", "first"), "first rules"),
                with_tool_instructions(named_tool("second", "second"), "second rules"),
            ])
            .unwrap();
        assert_eq!(
            installed.system_prompt().as_deref(),
            Some("explicit\n\nfirst rules\n\nsecond rules")
        );
        assert_eq!(base.system_prompt().as_deref(), Some("explicit"));
        let replaced = installed.pushing_tools([with_tool_instructions(
            named_tool("first", "replacement"),
            "new rules",
        )]);
        assert_eq!(
            replaced.system_prompt().as_deref(),
            Some("explicit\n\nnew rules\n\nsecond rules")
        );
        assert_eq!(
            replaced
                .without_tools(&["first", "second"])
                .system_prompt()
                .as_deref(),
            Some("explicit")
        );
    }

    #[test]
    fn strict_installation_rejects_existing_and_incoming_duplicates() {
        let base = Agent::new(
            ash_core::ModelId::new("model"),
            vec![named_tool("read", "original")],
        );
        assert!(base
            .clone()
            .installing_tools([named_tool("read", "other")])
            .is_err());
        assert!(base
            .clone()
            .installing_tools([named_tool("new", "first"), named_tool("new", "second"),])
            .is_err());
        assert_eq!(base.tools().count(), 1);
        assert_eq!(base.tools().next().unwrap().description(), "original");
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
        let inspect = base.clone().with_profile(profile).unwrap();
        let default = base
            .with_profile(Profile::builtin("default").unwrap())
            .unwrap();
        assert_eq!(inspect.tools().count(), 1);
        assert_eq!(inspect.system_prompt().as_deref(), Some("inspect rules"));
        assert_eq!(default.tools().count(), 2);
        assert!(!default.system_prompt().unwrap().contains("inspect rules"));
    }

    #[test]
    fn profile_changes_resolve_the_full_catalog_and_latest_implementation() {
        let restricted = Profile::parse(
            "inspect",
            "---\ndescription: Inspect\ntools: read\n---\ninspect",
        )
        .unwrap();
        let agent = Agent::new(
            ModelId::new("test"),
            vec![named_tool("read", "old"), named_tool("write", "write")],
        )
        .with_profile(restricted.clone())
        .unwrap()
        .pushing_tools([named_tool("read", "new")])
        .with_profile(Profile::builtin("default").unwrap())
        .unwrap();
        assert_eq!(agent.tools().count(), 2);
        assert_eq!(agent.tools().next().unwrap().description(), "new");
        let agent = agent.with_profile(restricted).unwrap();
        assert_eq!(agent.tools().count(), 1);
        assert_eq!(agent.tools().next().unwrap().description(), "new");
    }
}
