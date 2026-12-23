use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ash_core::{
    AshError, EffectiveContext, ModelItem, Tool, ToolContribution, ToolDefinition, ToolEffect,
    ToolError, ToolOutput, ToolPolicy, ToolPreview,
};

use crate::{Agent, Profile};

/// Tools and skill activations owned by one execution, never shared with Agent definitions.
#[derive(Clone)]
pub(crate) struct Capabilities {
    source_tools: BTreeMap<String, ToolContribution>,
    loaded_skills: BTreeSet<String>,
    selected_tools: Vec<Arc<dyn Tool>>,
    // Derived from selected_tools at capability transitions, before candidate confirmation.
    model_entries: Vec<ModelTool>,
}

/// A model-facing entry. Search and call share the same execution-owned MCP targets.
/// Runner still applies policies to the resolved target, not the call envelope.
#[derive(Clone)]
enum ModelTool {
    Direct(Arc<dyn Tool>),
    McpCall {
        definition: ToolDefinition,
        targets: Arc<[Arc<dyn Tool>]>,
    },
}

impl ModelTool {
    fn name(&self) -> &str {
        match self {
            Self::Direct(tool) => tool.name(),
            Self::McpCall { definition, .. } => &definition.name,
        }
    }

    fn definition(&self) -> ToolDefinition {
        match self {
            Self::Direct(tool) => tool.definition(),
            Self::McpCall { definition, .. } => definition.clone(),
        }
    }
}

impl Capabilities {
    pub(crate) fn new(agent: &Agent) -> Self {
        let selected_tools = Self::base_tools(agent);
        let model_entries = selected_tools
            .iter()
            .cloned()
            .map(ModelTool::Direct)
            .collect();
        Self {
            source_tools: BTreeMap::new(),
            loaded_skills: BTreeSet::new(),
            selected_tools,
            model_entries,
        }
    }

    fn base_tools(agent: &Agent) -> Vec<Arc<dyn Tool>> {
        agent.config.profile.as_ref().map_or_else(
            || agent.catalog.clone(),
            |profile| profile.available_tools(&agent.catalog),
        )
    }

    fn profile_tools(
        &self,
        agent: &Agent,
        profile: &Profile,
        available: &[Arc<dyn Tool>],
    ) -> Result<Vec<Arc<dyn Tool>>, AshError> {
        let names = profile.tools();
        if let Some(names) = names {
            let unknown = names
                .iter()
                .filter(|name| {
                    !available.iter().any(|tool| tool.name() == name.as_str())
                        && !agent.extensions.iter().any(|source| {
                            self.source_tools.contains_key(source.id())
                                && source.tool_names().contains(&name.as_str())
                        })
                })
                .collect::<Vec<_>>();
            if !unknown.is_empty() {
                return Err(AshError::Config(
                    format!(
                        "profile {} references unavailable tools: {unknown:?}",
                        profile.name()
                    )
                    .into(),
                ));
            }
        }
        Ok(available
            .iter()
            .filter(|tool| match self.policy(tool.name()) {
                Some(ToolPolicy::Mcp) => Self::mcp_selected(profile),
                Some(ToolPolicy::Skill) => Self::skills_selected(profile),
                Some(ToolPolicy::Selected) | None => {
                    names.is_none_or(|names| names.iter().any(|name| name == tool.name()))
                }
            })
            .cloned()
            .collect())
    }

    fn skills_selected(profile: &Profile) -> bool {
        profile.skills().is_none_or(|names| !names.is_empty())
    }

    fn mcp_selected(profile: &Profile) -> bool {
        profile.mcp_servers().is_none_or(|names| !names.is_empty())
    }

    /// The capability-selection policy currently contributing a tool name.
    fn policy(&self, name: &str) -> Option<ToolPolicy> {
        self.source_tools.values().find_map(|contribution| {
            contribution
                .tools
                .iter()
                .any(|tool| tool.name() == name)
                .then_some(contribution.policy)
        })
    }

    fn available<'a>(&'a self, agent: &'a Agent) -> impl Iterator<Item = &'a Arc<dyn Tool>> {
        agent.catalog.iter().chain(
            self.source_tools
                .values()
                .flat_map(|contribution| &contribution.tools),
        )
    }

    pub(crate) fn refresh(
        &mut self,
        agent: &Agent,
        refreshed: Vec<(String, ToolContribution)>,
        context: &EffectiveContext,
    ) -> Result<(), AshError> {
        for (kind, tools) in refreshed {
            self.source_tools.insert(kind, tools);
        }
        let available = self.available(agent).cloned().collect::<Vec<_>>();
        let has_mcp = self
            .source_tools
            .values()
            .any(|source| source.policy == ToolPolicy::Mcp);
        let mut names = BTreeSet::new();
        for tool in &available {
            if has_mcp
                && matches!(
                    tool.name(),
                    crate::mcp_discovery::SEARCH | crate::mcp_discovery::CALL
                )
            {
                return Err(AshError::Config(
                    format!("reserved MCP entry point: {}", tool.name()).into(),
                ));
            }
            if !names.insert(tool.name()) {
                return Err(AshError::Config(
                    format!("conflicting tool name: {}", tool.name()).into(),
                ));
            }
        }
        let selected = match &agent.config.profile {
            Some(profile) => self.profile_tools(agent, profile, &available)?,
            None => available,
        };
        // Keep the order of surviving definitions while adopting refreshed executors.
        let mut selected = selected;
        selected.sort_by_key(|tool| {
            self.selected_tools
                .iter()
                .position(|previous| previous.name() == tool.name())
                .unwrap_or(usize::MAX)
        });
        self.selected_tools = selected;
        if let Some(skill) = context.active_skill() {
            self.validate_tool_names(agent, &skill.tools)?;
        }
        for name in context
            .skills()
            .iter()
            .filter(|skill| self.loaded_skills.contains(&skill.name))
            .flat_map(|skill| &skill.tools)
            .filter(|name| {
                self.available(agent)
                    .any(|tool| tool.name() == name.as_str())
            })
        {
            self.validate_tool_name(agent, name)?;
        }
        self.refresh_model_entries(agent)?;
        Ok(())
    }

    fn validate_tool_name(&self, agent: &Agent, name: &str) -> Result<(), ToolError> {
        if self.selected_tools.iter().any(|tool| tool.name() == name) {
            return Ok(());
        }
        if let Some(profile) = &agent.config.profile {
            if self.available(agent).any(|tool| tool.name() == name) {
                return Err(ToolError::Execution(format!(
                    "profile {} does not allow skill to enable tool: {name}",
                    profile.name()
                )));
            }
        }
        Err(ToolError::Execution(format!(
            "unregistered capability tool: {name}"
        )))
    }

    fn validate_tool_names(&self, agent: &Agent, names: &[String]) -> Result<(), ToolError> {
        names
            .iter()
            .try_for_each(|name| self.validate_tool_name(agent, name))
    }

    pub(crate) fn validate_output(
        &self,
        agent: &Agent,
        output: &ToolOutput,
    ) -> Result<(), ToolError> {
        output.effects.iter().try_for_each(|effect| match effect {
            ToolEffect::SkillLoaded { tools, .. } => self.validate_tool_names(agent, tools),
        })
    }

    pub(crate) fn apply_output(
        &mut self,
        agent: &Agent,
        output: &ToolOutput,
    ) -> Result<(), ToolError> {
        self.validate_output(agent, output)?;
        for effect in &output.effects {
            match effect {
                ToolEffect::SkillLoaded { name, .. } => {
                    self.loaded_skills.insert(name.clone());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn apply_items(
        &mut self,
        agent: &Agent,
        items: &[ModelItem],
    ) -> Result<(), ToolError> {
        for call in items.iter().filter_map(ModelItem::tool_call) {
            if let Ok(output) = &call.result {
                self.apply_output(agent, output)?;
            }
        }
        Ok(())
    }

    pub(crate) fn selected_tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.selected_tools.iter()
    }

    fn refresh_model_entries(&mut self, agent: &Agent) -> Result<(), ToolError> {
        let mut mcp_sources = self
            .source_tools
            .values()
            .filter(|source| source.policy == ToolPolicy::Mcp)
            .peekable();
        if mcp_sources.peek().is_none() {
            self.model_entries = self
                .selected_tools
                .iter()
                .cloned()
                .map(ModelTool::Direct)
                .collect();
            return Ok(());
        }
        let gateway_enabled = agent
            .config
            .profile
            .as_ref()
            .is_none_or(|profile| profile.mcp_servers() != Some([].as_slice()));
        let names = mcp_sources
            .flat_map(|source| &source.tools)
            .map(|tool| tool.name())
            .collect::<BTreeSet<_>>();
        let (mcp, direct): (Vec<_>, Vec<_>) = self
            .selected_tools()
            .cloned()
            .partition(|tool| names.contains(tool.name()));
        let mut entries = direct
            .into_iter()
            .map(ModelTool::Direct)
            .collect::<Vec<_>>();
        if gateway_enabled {
            let targets: Arc<[_]> = mcp.into();
            entries.push(ModelTool::Direct(crate::mcp_discovery::search_tool(
                targets.clone(),
            )?));
            entries.push(ModelTool::McpCall {
                definition: crate::mcp_discovery::call_definition()?,
                targets,
            });
        }
        self.model_entries = entries;
        Ok(())
    }

    pub(crate) fn finish_preview(
        &self,
        name: &str,
        preview: &mut ToolPreview,
        output: &ToolOutput,
    ) {
        match self.model_entries.iter().find(|tool| tool.name() == name) {
            Some(ModelTool::Direct(tool)) => tool.finish_preview(preview, output),
            Some(ModelTool::McpCall { .. }) => preview.changes = output.changes,
            None => {}
        }
    }

    /// Resolve the selected executor before Runner applies timeout and permit policies.
    pub(crate) fn execution_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<(&dyn Tool, serde_json::Value), ToolError> {
        let entry = self
            .model_entries
            .iter()
            .find(|tool| tool.name() == name)
            .ok_or_else(|| ToolError::Execution(format!("unknown tool: {name}")))?;
        match entry {
            ModelTool::Direct(tool) => Ok((tool.as_ref(), arguments)),
            ModelTool::McpCall { targets, .. } => {
                crate::mcp_discovery::resolve_call(targets.iter(), arguments)
            }
        }
    }

    pub(crate) fn preview(&self, name: &str, input: &serde_json::Value) -> ToolPreview {
        match self.model_entries.iter().find(|tool| tool.name() == name) {
            Some(ModelTool::Direct(tool)) => tool.preview(input),
            Some(ModelTool::McpCall { .. }) => crate::mcp_discovery::call_preview(input),
            None => ToolPreview::generic(input),
        }
        .bounded()
    }

    pub(crate) fn definitions(&self) -> Vec<ToolDefinition> {
        self.model_entries
            .iter()
            .map(ModelTool::definition)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentConfig, Profile};
    use ash_core::{ActiveSkill, ContextUpdate, ModelId, SkillEntry};

    fn agent() -> Agent {
        let tools = ["read", "write"]
            .map(|name| ash_core::define_tool(name, name, |_, (): ()| async { Ok("ok") }).unwrap())
            .to_vec();
        Agent::new(ModelId::new("test"), tools)
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::parse("empty", "---\ndescription: empty\ntools: ''\n---\nnone")
                        .unwrap(),
                ),
                None,
            ))
            .unwrap()
    }

    fn tool(name: &str, description: &str) -> Arc<dyn Tool> {
        ash_core::define_tool(name, description, |_, (): ()| async { Ok("ok") }).unwrap()
    }

    struct Vocabulary {
        source: &'static str,
        names: &'static [&'static str],
    }
    #[async_trait::async_trait]
    impl ash_core::Extension for Vocabulary {
        fn id(&self) -> &str {
            self.source
        }
        fn tool_names(&self) -> &[&str] {
            self.names
        }
        async fn prepare(
            &self,
            _: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            Ok(ash_core::PrepareOutput::default())
        }
    }

    #[test]
    fn a_role_sources_declaration_does_not_require_product_names() {
        let profile = Profile::parse(
            "worker",
            "---\ndescription: worker\ntools: read, optional\n---\nbody",
        )
        .unwrap();
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
            .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
            .unwrap()
            .with_extensions(vec![Arc::new(Vocabulary {
                source: "role-source",
                names: &["optional"],
            })]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "role-source".into(),
                    ToolContribution {
                        tools: vec![],
                        policy: ToolPolicy::Selected,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read"]
        );
    }

    fn search_tools(output: &ToolOutput) -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(&output.text).unwrap()["tools"].clone()
    }

    async fn invoke_mcp(
        capabilities: &Capabilities,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let (tool, arguments) = capabilities.execution_tool(name, arguments)?;
        tool.execute(
            ash_core::ToolContext {
                session_id: ash_core::SessionId::new(),
                turn_id: ash_core::TurnId::new(),
                part_id: ash_core::PartId::new(),
                cancellation: ash_core::CancellationToken::new(),
                deadline: None,
            },
            arguments,
        )
        .await
    }

    #[test]
    fn mcp_previews_identify_the_search_and_target_without_exposing_arguments() {
        let agent = Agent::new(ModelId::new("test"), vec![]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![tool("remote", "remote")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        let query = serde_json::json!({"query": "find files"});
        assert_eq!(
            capabilities
                .preview(crate::mcp_discovery::SEARCH, &query)
                .description,
            "find files"
        );
        let input = serde_json::json!({"name":"remote","arguments":{"query":"detail only"}});
        let mut preview = capabilities.preview(crate::mcp_discovery::CALL, &input);
        assert_eq!(preview.description, "remote");
        let output = ToolOutput {
            changes: Some(ash_core::LineChanges {
                additions: 3,
                deletions: 1,
            }),
            ..ToolOutput::default()
        };
        capabilities.finish_preview(crate::mcp_discovery::CALL, &mut preview, &output);
        assert_eq!(preview.changes, output.changes);
    }

    #[tokio::test]
    async fn mcp_search_discovers_schemas_and_supports_exact_names_and_empty_queries() {
        let agent = Agent::new(ModelId::new("test"), vec![]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![
                            tool("mcp__github__issues", "List repository issues"),
                            tool("mcp__slack__send", "Send a message"),
                        ],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        for query in ["mcp__github__issues", "github issues", "repository"] {
            let result = invoke_mcp(
                &capabilities,
                "mcp_search",
                serde_json::json!({"query":query}),
            )
            .await
            .unwrap();
            let definitions: Vec<ToolDefinition> =
                serde_json::from_value(search_tools(&result)).unwrap();
            assert_eq!(definitions.len(), 1);
            assert_eq!(definitions[0].name, "mcp__github__issues");
            assert_eq!(
                definitions[0].parameters_schema,
                tool("unused", "unused").parameters_schema()
            );
        }
        let result = invoke_mcp(
            &capabilities,
            "mcp_search",
            serde_json::json!({"query":"missing"}),
        )
        .await
        .unwrap();
        assert!(search_tools(&result).as_array().unwrap().is_empty());
        let result = invoke_mcp(&capabilities, "mcp_search", serde_json::json!({"query":""}))
            .await
            .unwrap();
        assert_eq!(search_tools(&result).as_array().unwrap().len(), 2);
        let definitions = capabilities.definitions();
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(capabilities.definitions(), definitions);
        let result = invoke_mcp(&capabilities, "mcp_search", serde_json::json!({"query":""}))
            .await
            .unwrap();
        assert!(search_tools(&result).as_array().unwrap().is_empty());
        assert!(invoke_mcp(
            &capabilities,
            "mcp_call",
            serde_json::json!({"name":"mcp__github__issues","arguments":{}})
        )
        .await
        .is_err());
    }

    #[test]
    fn explicit_empty_mcp_selection_removes_gateway_entries() {
        let profile = Profile::parse(
            "coordinator",
            "---\ndescription: test\ntools: read\nmcp_servers: []\n---\nbody",
        )
        .unwrap();
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
            .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
            .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert!(capabilities.definitions().iter().all(|definition| {
            !matches!(
                definition.name.as_str(),
                crate::mcp_discovery::SEARCH | crate::mcp_discovery::CALL
            )
        }));
    }

    #[tokio::test]
    async fn strict_profiles_select_mcp_servers_without_naming_leaf_tools() {
        let profile = Profile::parse(
            "coordinator",
            "---\ndescription: test\ntools: read\nmcp_servers: [github]\n---\nbody",
        )
        .unwrap();
        let agent = Agent::new(
            ModelId::new("test"),
            vec![tool("read", "read"), tool("bash", "bash")],
        )
        .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
        .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![ash_core::define_tool(
                            "mcp__github__issues",
                            "Issues",
                            |_, _: serde_json::Value| async { Ok("ok") },
                        )
                        .unwrap()],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert!(capabilities
            .execution_tool("bash", serde_json::json!({}))
            .is_err());
        let result = invoke_mcp(
            &capabilities,
            "mcp_search",
            serde_json::json!({"query":"mcp__github__issues"}),
        )
        .await
        .unwrap();
        let definitions: Vec<ToolDefinition> =
            serde_json::from_value(search_tools(&result)).unwrap();
        assert_eq!(
            definitions
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["mcp__github__issues"]
        );
        invoke_mcp(
            &capabilities,
            "mcp_call",
            serde_json::json!({"name":"mcp__github__issues","arguments":{}}),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mcp_search_and_call_keep_their_selected_snapshot_across_refresh() {
        let agent = Agent::new(ModelId::new("test"), vec![])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::parse(
                        "limited",
                        "---\ndescription: limited\ntools: allowed\n---\nbody",
                    )
                    .unwrap(),
                ),
                None,
            ))
            .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        let remote = |description: &str, text: &'static str| {
            ash_core::define_tool(
                "allowed",
                description,
                move |_, _: serde_json::Value| async move { Ok(text) },
            )
            .unwrap()
        };
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![remote("old", "old")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        let definitions = capabilities.definitions();
        assert_eq!(
            definitions
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["mcp_search", "mcp_call"]
        );
        let result = invoke_mcp(
            &capabilities,
            "mcp_search",
            serde_json::json!({"query":"hidden"}),
        )
        .await
        .unwrap();
        assert!(search_tools(&result).as_array().unwrap().is_empty());
        assert!(invoke_mcp(
            &capabilities,
            "mcp_call",
            serde_json::json!({"name":"hidden","arguments":{}})
        )
        .await
        .is_err());
        let previous = capabilities.clone();
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![remote("new", "new")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(capabilities.definitions(), definitions);
        for (snapshot, expected) in [(&previous, "old"), (&capabilities, "new")] {
            let output = invoke_mcp(
                snapshot,
                "mcp_call",
                serde_json::json!({"name":"allowed","arguments":{}}),
            )
            .await
            .unwrap();
            assert_eq!(output.text, expected);

            let result = invoke_mcp(
                snapshot,
                "mcp_search",
                serde_json::json!({"query":"allowed"}),
            )
            .await
            .unwrap();
            let tools: Vec<ToolDefinition> = serde_json::from_value(search_tools(&result)).unwrap();
            assert_eq!(tools[0].description, expected);
        }
    }

    #[tokio::test]
    async fn strict_profiles_leave_remote_selection_to_the_mcp_source() {
        let agent = Agent::new(ModelId::new("test"), vec![])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::parse(
                        "limited",
                        "---\ndescription: limited\ntools: allowed\n---\nbody",
                    )
                    .unwrap(),
                ),
                None,
            ))
            .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![
                            ash_core::define_tool(
                                "allowed",
                                "allowed",
                                |_, _: serde_json::Value| async { Ok("ok") },
                            )
                            .unwrap(),
                            ash_core::define_tool(
                                "hidden",
                                "hidden",
                                |_, _: serde_json::Value| async { Ok("ok") },
                            )
                            .unwrap(),
                        ],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        let result = invoke_mcp(
            &capabilities,
            "mcp_search",
            serde_json::json!({"query":"hidden"}),
        )
        .await
        .unwrap();
        let definitions: Vec<ToolDefinition> =
            serde_json::from_value(search_tools(&result)).unwrap();
        assert_eq!(definitions[0].name, "hidden");
        invoke_mcp(
            &capabilities,
            "mcp_call",
            serde_json::json!({"name":"hidden","arguments":{}}),
        )
        .await
        .unwrap();
    }

    #[test]
    fn mcp_execution_resolves_only_selected_remote_targets_and_validates_the_envelope() {
        let agent = Agent::new(ModelId::new("test"), vec![tool("ordinary", "ordinary")]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![tool("remote", "remote")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        for arguments in [
            serde_json::json!({"name": "ordinary", "arguments": {}}),
            serde_json::json!({"name": "missing", "arguments": {}}),
            serde_json::json!({"name": "remote", "arguments": []}),
            serde_json::json!({"name": "remote", "arguments": {}, "extra": true}),
        ] {
            assert!(capabilities.execution_tool("mcp_call", arguments).is_err());
        }
        assert!(capabilities
            .execution_tool("remote", serde_json::json!({}))
            .is_err());
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert!(capabilities
            .execution_tool(
                "mcp_call",
                serde_json::json!({"name": "remote", "arguments": {}})
            )
            .is_err());
    }

    #[test]
    fn mcp_entry_points_reject_name_collisions() {
        let agent = Agent::new(ModelId::new("test"), vec![tool("mcp_call", "custom")]);
        let mut capabilities = Capabilities::new(&agent);
        assert!(capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![tool("remote", "remote")],
                        policy: ToolPolicy::Mcp
                    }
                )],
                &EffectiveContext::default()
            )
            .is_err());
    }

    struct Source(Option<Vec<Arc<dyn Tool>>>);

    #[async_trait::async_trait]
    impl ash_core::Extension for Source {
        fn id(&self) -> &str {
            "test-source"
        }

        async fn prepare(
            &self,
            _: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            Ok(ash_core::PrepareOutput {
                sections: Vec::new(),
                tools: self.0.clone().map(|tools| ToolContribution {
                    tools,
                    policy: ToolPolicy::Selected,
                }),
            })
        }
    }

    async fn prepare(agent: &Agent, capabilities: &mut Capabilities) -> Result<(), AshError> {
        let cancellation = ash_core::CancellationToken::new();
        let observed = crate::extension::observe(
            &agent.extensions,
            &Default::default(),
            &ash_core::PrepareContext {
                session_id: ash_core::SessionId::new(),
                turn_id: ash_core::TurnId::new(),
                working_directory: std::path::Path::new("."),
                cancellation: &cancellation,
                boundary: ash_core::PrepareBoundary::Start,
            },
        )
        .await?;
        capabilities.refresh(
            agent,
            observed.tools,
            &EffectiveContext::from_iter(observed.updates.iter()),
        )
    }

    #[tokio::test]
    async fn unchanged_sources_preserve_base_definitions_and_executors() {
        let read = tool("read", "read");
        let write = tool("write", "write");
        let agent = Agent::new(ModelId::new("test"), vec![read.clone(), write.clone()])
            .with_extensions(vec![Arc::new(Source(None))]);
        let mut capabilities = Capabilities::new(&agent);
        let before = capabilities.definitions();
        prepare(&agent, &mut capabilities).await.unwrap();
        assert_eq!(capabilities.definitions(), before);
        assert!(Arc::ptr_eq(
            capabilities.selected_tools().next().unwrap(),
            &read
        ));
        assert!(Arc::ptr_eq(
            capabilities.selected_tools().nth(1).unwrap(),
            &write
        ));
    }

    #[tokio::test]
    async fn duplicate_base_names_are_rejected_during_preparation() {
        let agent = Agent::new(
            ModelId::new("test"),
            vec![tool("read", "one"), tool("read", "two")],
        );
        let mut capabilities = Capabilities::new(&agent);
        assert!(prepare(&agent, &mut capabilities).await.is_err());
    }

    #[tokio::test]
    async fn profiles_resolve_extension_tools_in_either_configuration_order() {
        let config = AgentConfig::new(
            ModelId::new("test"),
            Some(
                Profile::parse(
                    "remote",
                    "---\ndescription: remote\ntools: remote\n---\nbody",
                )
                .unwrap(),
            ),
            None,
        );
        let remote = tool("remote", "remote tool");
        let source: Arc<dyn ash_core::Extension> = Arc::new(Source(Some(vec![remote.clone()])));
        let base = Agent::new(ModelId::new("test"), vec![tool("read", "read")]);
        for agent in [
            base.clone()
                .configure(&config)
                .unwrap()
                .with_extensions(vec![source.clone()]),
            base.with_extensions(vec![source])
                .configure(&config)
                .unwrap(),
        ] {
            let mut capabilities = Capabilities::new(&agent);
            prepare(&agent, &mut capabilities).await.unwrap();
            assert_eq!(capabilities.selected_tools().count(), 1);
            assert!(Arc::ptr_eq(
                capabilities.selected_tools().next().unwrap(),
                &remote
            ));
        }
    }

    #[tokio::test]
    async fn complete_catalog_validation_rejects_unknown_profile_tools() {
        let agent = Agent::new(ModelId::new("test"), vec![])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::parse(
                        "remote",
                        "---\ndescription: remote\ntools: remote, missing\n---\nbody",
                    )
                    .unwrap(),
                ),
                None,
            ))
            .unwrap()
            .with_extensions(vec![Arc::new(Source(Some(vec![tool("remote", "remote")])))]);
        let mut capabilities = Capabilities::new(&agent);
        let error = prepare(&agent, &mut capabilities).await.unwrap_err();
        assert!(
            matches!(error, AshError::Config(message) if message.to_string().contains("missing") && !message.to_string().contains("\"remote\""))
        );
    }

    #[test]
    fn profile_filtering_does_not_reenable_unselected_base_or_collaboration_tools() {
        let agent = agent();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "collaboration".into(),
                    ToolContribution {
                        tools: vec![tool("send_message", "send"), tool("wait_agent", "wait")],
                        policy: ToolPolicy::Selected,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            [] as [&str; 0]
        );
    }

    #[test]
    fn omitted_tool_lists_select_all_local_and_collaboration_tools() {
        let agent = Agent::new(
            ModelId::new("test"),
            vec![tool("read", "read"), tool("write", "write")],
        )
        .configure(&AgentConfig::new(
            ModelId::new("test"),
            Some(Profile::builtin("default").unwrap()),
            None,
        ))
        .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "collaboration".into(),
                    ToolContribution {
                        tools: vec![
                            tool("send_message", "send"),
                            tool("wait_agent", "wait"),
                            tool("list_agents", "list"),
                        ],
                        policy: ToolPolicy::Selected,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read", "write", "send_message", "wait_agent", "list_agents"]
        );
    }

    fn coordinator_profile() -> Profile {
        Profile::parse("coordinator", "---\ndescription: Fixed capability selection fixture\ntools: spawn_agent, followup_task, send_message, list_agents, interrupt_agent\nskills: []\nmcp_servers: []\n---\nSelect only the fixture's explicit tools.").unwrap()
    }

    #[test]
    fn known_collaboration_tools_may_be_absent_from_a_role() {
        let agent = Agent::new(ModelId::new("test"), vec![])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(coordinator_profile()),
                None,
            ))
            .unwrap()
            .with_extensions(vec![Arc::new(Vocabulary {
                source: "collaboration",
                names: &["interrupt_agent"],
            })]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "collaboration".into(),
                    ToolContribution {
                        tools: vec![
                            tool("spawn_agent", "spawn"),
                            tool("send_message", "send"),
                            tool("followup_task", "followup"),
                            tool("list_agents", "list"),
                        ],
                        policy: ToolPolicy::Selected,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert!(!capabilities
            .selected_tools()
            .any(|tool| tool.name() == "interrupt_agent"));
    }

    #[test]
    fn strict_coordinator_profile_keeps_only_its_listed_collaboration_tools() {
        let agent = Agent::new(
            ModelId::new("test"),
            vec![
                tool("read", "read"),
                tool("write", "write"),
                tool("bash", "bash"),
                tool("edit", "edit"),
            ],
        )
        .configure(&AgentConfig::new(
            ModelId::new("test"),
            Some(coordinator_profile()),
            None,
        ))
        .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![
                    (
                        "skills".into(),
                        ToolContribution {
                            tools: vec![tool("skill", "load")],
                            policy: ToolPolicy::Skill,
                        },
                    ),
                    (
                        "mcp".into(),
                        ToolContribution {
                            tools: vec![tool("remote", "remote")],
                            policy: ToolPolicy::Mcp,
                        },
                    ),
                    (
                        "collaboration".into(),
                        ToolContribution {
                            tools: vec![
                                tool("spawn_agent", "spawn"),
                                tool("send_message", "send"),
                                tool("followup_task", "followup"),
                                tool("wait_agent", "wait"),
                                tool("list_agents", "list"),
                                tool("interrupt_agent", "interrupt"),
                            ],
                            policy: ToolPolicy::Selected,
                        },
                    ),
                ],
                &EffectiveContext::default(),
            )
            .unwrap();
        let mut names = capabilities
            .selected_tools()
            .map(|tool| tool.name())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "followup_task",
                "interrupt_agent",
                "list_agents",
                "send_message",
                "spawn_agent",
            ]
        );
        let denied = capabilities
            .apply_output(
                &agent,
                &ToolOutput {
                    effects: vec![ToolEffect::SkillLoaded {
                        name: "writer".into(),
                        tools: vec!["write".into()],
                    }],
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(denied.to_string().contains("write"));
        assert!(!capabilities
            .selected_tools()
            .any(|tool| tool.name() == "write"));
        let updates = [ContextUpdate::ActiveSkill {
            skill: Some(ActiveSkill {
                name: "writer".into(),
                source: None,
                body: String::new(),
                tools: vec!["write".into()],
            }),
        }];
        let records = updates.map(ash_core::ContextRecord::new);
        let error = capabilities
            .refresh(&agent, vec![], &EffectiveContext::from_iter(&records))
            .unwrap_err();
        assert!(error.to_string().contains("write"));
    }

    #[test]
    fn strict_profiles_require_a_collaboration_source_for_unavailable_role_tools() {
        let profile = Profile::parse(
            "worker",
            "---\ndescription: worker\ntools: read, spawn_agent\n---\nbody",
        )
        .unwrap();
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
            .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
            .unwrap();
        for source in [None, Some("custom")] {
            let mut capabilities = Capabilities::new(&agent);
            let contributions = source
                .map(|source| {
                    vec![(
                        source.into(),
                        ToolContribution {
                            tools: vec![],
                            policy: ToolPolicy::Selected,
                        },
                    )]
                })
                .unwrap_or_default();
            let error = capabilities
                .refresh(&agent, contributions, &EffectiveContext::default())
                .expect_err("missing collaboration must not silently omit spawn_agent");
            assert!(
                matches!(error, AshError::Config(error) if error.to_string().contains("spawn_agent"))
            );
        }
    }

    #[test]
    fn strict_profiles_ignore_declared_role_tools_but_reject_typos() {
        let profile = Profile::parse(
            "explore",
            "---\ndescription: explore\ntools: read, spawn_agent, wait_agent, interrupt_agent\n---\nbody",
        )
        .unwrap();
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
            .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
            .unwrap()
            .with_extensions(vec![Arc::new(Vocabulary {
                source: "collaboration",
                names: &["spawn_agent", "interrupt_agent"],
            })]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "collaboration".into(),
                    ToolContribution {
                        tools: vec![
                            tool("send_message", "send"),
                            tool("wait_agent", "wait"),
                            tool("list_agents", "list"),
                        ],
                        policy: ToolPolicy::Selected,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read", "wait_agent"]
        );
        let typo = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
            .configure(&AgentConfig::new(
                ModelId::new("test"),
                Some(
                    Profile::parse(
                        "explore",
                        "---\ndescription: explore\ntools: read, spawn_agnet\n---\nbody",
                    )
                    .unwrap(),
                ),
                None,
            ))
            .unwrap();
        let mut capabilities = Capabilities::new(&typo);
        let error = capabilities
            .refresh(&typo, vec![], &EffectiveContext::default())
            .unwrap_err();
        assert!(error.to_string().contains("spawn_agnet"));
    }

    #[test]
    fn strict_selected_contributions_follow_tool_names_regardless_of_source_id() {
        let profile = Profile::parse(
            "reader",
            "---\ndescription: reader\ntools: read, allowed\n---\nbody",
        )
        .unwrap();
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
            .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
            .unwrap();
        for source in ["skills", "mcp", "custom", "renamed"] {
            let mut capabilities = Capabilities::new(&agent);
            capabilities
                .refresh(
                    &agent,
                    vec![(
                        source.into(),
                        ToolContribution {
                            tools: vec![tool("allowed", "allowed"), tool("denied", "denied")],
                            policy: ToolPolicy::Selected,
                        },
                    )],
                    &EffectiveContext::default(),
                )
                .unwrap();
            assert_eq!(
                capabilities
                    .selected_tools()
                    .map(|tool| tool.name())
                    .collect::<Vec<_>>(),
                ["read", "allowed"],
                "source: {source}"
            );
        }
    }

    #[test]
    fn skill_loaders_follow_skill_selection_independently_of_source_and_tool_names() {
        for (scope, expected) in [
            ("", vec!["read", "custom_loader"]),
            ("skills: []\n", vec!["read"]),
            ("skills: [writer]\n", vec!["read", "custom_loader"]),
        ] {
            let profile = Profile::parse(
                "reader",
                &format!("---\ndescription: reader\ntools: read\n{scope}---\nbody"),
            )
            .unwrap();
            let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")])
                .configure(&AgentConfig::new(ModelId::new("test"), Some(profile), None))
                .unwrap();
            for source in ["skills", "custom", "renamed"] {
                let mut capabilities = Capabilities::new(&agent);
                capabilities
                    .refresh(
                        &agent,
                        vec![(
                            source.into(),
                            ToolContribution {
                                tools: vec![tool("custom_loader", "load")],
                                policy: ToolPolicy::Skill,
                            },
                        )],
                        &EffectiveContext::default(),
                    )
                    .unwrap();
                assert_eq!(
                    capabilities
                        .selected_tools()
                        .map(|tool| tool.name())
                        .collect::<Vec<_>>(),
                    expected,
                    "source: {source}, scope: {scope:?}"
                );
            }
        }
    }

    #[test]
    fn source_refresh_replaces_executors_and_revokes_tools_without_reordering_survivors() {
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![tool("first", "old"), tool("second", "second")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        let replacement = tool("first", "new");
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![
                            tool("second", "second"),
                            replacement.clone(),
                            tool("third", "third"),
                        ],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read", "first", "second", "third"]
        );
        assert!(Arc::ptr_eq(
            capabilities.selected_tools().nth(1).unwrap(),
            &replacement
        ));
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![tool("third", "third")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .selected_tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read", "third"]
        );
    }

    #[test]
    fn loaded_skill_tools_follow_current_source_availability_and_implementations() {
        let agent = agent();
        let mut capabilities = Capabilities::new(&agent);
        let updates = [ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: String::new(),
                tools: vec!["remote".into()],
            }],
        }];
        let records = updates.map(ash_core::ContextRecord::new);
        let context = EffectiveContext::from_iter(&records);
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![tool("remote", "old")],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &context,
            )
            .unwrap();
        capabilities
            .apply_output(
                &agent,
                &ToolOutput {
                    effects: vec![ToolEffect::SkillLoaded {
                        name: "review".into(),
                        tools: vec!["remote".into()],
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let replacement = tool("remote", "new");
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![replacement.clone()],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &context,
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            capabilities.selected_tools().next().unwrap(),
            &replacement
        ));
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &context,
            )
            .unwrap();
        assert!(capabilities.selected_tools().next().is_none());
        capabilities
            .refresh(
                &agent,
                vec![(
                    "mcp".into(),
                    ToolContribution {
                        tools: vec![replacement.clone()],
                        policy: ToolPolicy::Mcp,
                    },
                )],
                &context,
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            capabilities.selected_tools().next().unwrap(),
            &replacement
        ));
    }

    #[test]
    fn refreshing_loaded_and_active_skills_preserves_tool_definition_order() {
        let agent = Agent::new(
            ModelId::new("test"),
            vec![tool("read", "read"), tool("write", "write")],
        )
        .configure(&AgentConfig::new(
            ModelId::new("test"),
            Some(
                Profile::parse(
                    "writer",
                    "---\ndescription: writer\ntools: read, write\n---\nbody",
                )
                .unwrap(),
            ),
            None,
        ))
        .unwrap();
        let mut capabilities = Capabilities::new(&agent);
        let updates = [
            ContextUpdate::SkillCatalog {
                entries: vec![SkillEntry {
                    name: "review".into(),
                    description: String::new(),
                    tools: vec!["read".into()],
                }],
            },
            ContextUpdate::ActiveSkill {
                skill: Some(ActiveSkill {
                    name: "writer".into(),
                    source: None,
                    body: String::new(),
                    tools: vec!["write".into()],
                }),
            },
        ];
        let records = updates.map(ash_core::ContextRecord::new);
        let context = EffectiveContext::from_iter(&records);
        capabilities.refresh(&agent, vec![], &context).unwrap();
        capabilities
            .apply_output(
                &agent,
                &ToolOutput {
                    effects: vec![ToolEffect::SkillLoaded {
                        name: "review".into(),
                        tools: vec!["read".into()],
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let before = capabilities.definitions();
        capabilities.refresh(&agent, vec![], &context).unwrap();
        assert_eq!(capabilities.definitions(), before);
    }

    #[test]
    fn strict_profiles_reject_skill_tools_that_the_profile_did_not_select() {
        let agent = agent();
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .apply_output(
                &agent,
                &ToolOutput {
                    effects: vec![ToolEffect::SkillLoaded {
                        name: "review".into(),
                        tools: vec![],
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let updates = [ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: String::new(),
                tools: vec!["read".into()],
            }],
        }];
        let records = updates.map(ash_core::ContextRecord::new);
        let context = EffectiveContext::from_iter(&records);
        let error = capabilities.refresh(&agent, vec![], &context).unwrap_err();
        assert!(error.to_string().contains("read"));
        assert!(error.to_string().contains("does not allow"));
        let mut fresh = Capabilities::new(&agent);
        fresh.refresh(&agent, vec![], &context).unwrap();
        assert!(fresh.selected_tools().next().is_none());
    }
}
