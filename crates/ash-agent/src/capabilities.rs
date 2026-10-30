use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ash_core::{
    AshError, EffectiveContext, ExtensionKind, Item, Tool, ToolDefinition, ToolEffect, ToolError,
    ToolOutput,
};

use crate::Agent;

/// Tools and skill activations owned by one execution, never shared with Agent definitions.
#[derive(Clone)]
pub(crate) struct Capabilities {
    source_tools: BTreeMap<ExtensionKind, Vec<Arc<dyn Tool>>>,
    loaded_skills: BTreeSet<String>,
    tools: Vec<Arc<dyn Tool>>,
}

impl Capabilities {
    pub(crate) fn new(agent: &Agent) -> Self {
        Self {
            source_tools: BTreeMap::new(),
            loaded_skills: BTreeSet::new(),
            tools: agent.tools().cloned().collect(),
        }
    }

    fn available<'a>(&'a self, agent: &'a Agent) -> impl Iterator<Item = &'a Arc<dyn Tool>> {
        agent
            .catalog
            .iter()
            .chain(self.source_tools.values().flatten())
    }

    pub(crate) fn refresh(
        &mut self,
        agent: &Agent,
        refreshed: Vec<(ExtensionKind, Vec<Arc<dyn Tool>>)>,
        context: &EffectiveContext,
    ) -> Result<(), AshError> {
        for (kind, tools) in refreshed {
            self.source_tools.insert(kind, tools);
        }
        let available = self.available(agent).cloned().collect::<Vec<_>>();
        let mut names = BTreeSet::new();
        for tool in &available {
            if !names.insert(tool.name()) {
                return Err(AshError::Config(format!(
                    "conflicting tool name: {}",
                    tool.name()
                )));
            }
        }
        let selected = crate::agent::select_tool_names(agent.config.profile.as_ref(), &available)?;
        let previous = std::mem::replace(&mut self.tools, agent.tools().cloned().collect());
        let source_selection = self
            .source_tools
            .values()
            .flatten()
            .filter(|tool| selected.iter().any(|name| name == tool.name()))
            .cloned()
            .collect::<Vec<_>>();
        self.enable(source_selection);
        // These adapters remain available across Profiles.
        let adapters = self
            .source_tools
            .iter()
            .filter(|(kind, _)| {
                matches!(kind, ExtensionKind::Skills | ExtensionKind::Collaboration)
            })
            .flat_map(|(_, tools)| tools.iter().cloned())
            .collect::<Vec<_>>();
        self.enable(adapters);
        if let Some(skill) = context.active_skill() {
            self.enable_names(agent, &skill.tools)?;
        }
        let loaded_tools = context
            .skills()
            .iter()
            .filter(|skill| self.loaded_skills.contains(&skill.name))
            .flat_map(|skill| &skill.tools)
            .filter(|name| {
                self.available(agent)
                    .any(|tool| tool.name() == name.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        self.enable_names(agent, &loaded_tools)?;
        // Retain surviving definitions in their previous order, using current executors.
        let selected = std::mem::take(&mut self.tools);
        self.tools = previous
            .iter()
            .filter_map(|previous| selected.iter().find(|tool| tool.name() == previous.name()))
            .cloned()
            .collect();
        self.enable(selected);
        Ok(())
    }

    fn requested_tools(
        &self,
        agent: &Agent,
        output: &ToolOutput,
    ) -> Result<Vec<Arc<dyn Tool>>, ToolError> {
        output
            .effects
            .iter()
            .flat_map(|effect| match effect {
                ToolEffect::SkillLoaded { tools, .. } => tools,
            })
            .map(|name| self.find_available(agent, name).cloned())
            .collect()
    }

    fn find_available<'a>(
        &'a self,
        agent: &'a Agent,
        name: &str,
    ) -> Result<&'a Arc<dyn Tool>, ToolError> {
        self.available(agent)
            .find(|tool| tool.name() == name)
            .ok_or_else(|| ToolError::Execution(format!("unregistered capability tool: {name}")))
    }

    pub(crate) fn validate_output(
        &self,
        agent: &Agent,
        output: &ToolOutput,
    ) -> Result<(), ToolError> {
        self.requested_tools(agent, output).map(|_| ())
    }

    pub(crate) fn apply_output(
        &mut self,
        agent: &Agent,
        output: &ToolOutput,
    ) -> Result<(), ToolError> {
        let tools = self.requested_tools(agent, output)?;
        self.enable(tools);
        for effect in &output.effects {
            match effect {
                ToolEffect::SkillLoaded { name, .. } => {
                    self.loaded_skills.insert(name.clone());
                }
            }
        }
        Ok(())
    }

    fn enable_names(&mut self, agent: &Agent, names: &[String]) -> Result<(), ToolError> {
        let tools = names
            .iter()
            .map(|name| self.find_available(agent, name).cloned())
            .collect::<Result<Vec<_>, _>>()?;
        self.enable(tools);
        Ok(())
    }

    fn enable(&mut self, tools: impl IntoIterator<Item = Arc<dyn Tool>>) {
        for tool in tools {
            if !self
                .tools
                .iter()
                .any(|enabled| enabled.name() == tool.name())
            {
                self.tools.push(tool);
            }
        }
    }

    pub(crate) fn apply_items(&mut self, agent: &Agent, items: &[Item]) -> Result<(), ToolError> {
        for call in items.iter().filter_map(Item::tool_call) {
            if let Ok(output) = &call.result {
                self.apply_output(agent, output)?;
            }
        }
        Ok(())
    }

    pub(crate) fn tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.tools.iter()
    }

    pub(crate) fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|tool| tool.definition()).collect()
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

    struct Source(Option<Vec<Arc<dyn Tool>>>);

    #[async_trait::async_trait]
    impl ash_core::Extension for Source {
        fn kind(&self) -> ExtensionKind {
            ExtensionKind::Skills
        }

        async fn prepare(
            &self,
            _: &ash_core::PrepareContext<'_>,
        ) -> Result<ash_core::PrepareOutput, AshError> {
            Ok(ash_core::PrepareOutput::Skills {
                catalog: Vec::new(),
                active: None,
                tools: self.0.clone(),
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
                message_id: ash_core::MessageId::new(),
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
    async fn no_op_extensions_preserve_explicit_installations_and_replacements() {
        let base = agent();
        let read = base.catalog[0].clone();
        let write = tool("write", "latest write");
        let agent = base
            .installing_tools([read.clone()])
            .unwrap()
            .pushing_tools([write.clone()])
            .with_extensions(vec![Arc::new(Source(None))]);
        let mut capabilities = Capabilities::new(&agent);
        let before = capabilities.definitions();
        prepare(&agent, &mut capabilities).await.unwrap();
        assert_eq!(capabilities.definitions(), before);
        let tools = capabilities.tools().collect::<Vec<_>>();
        assert!(Arc::ptr_eq(tools[0], &read));
        assert!(Arc::ptr_eq(tools[1], &write));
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
            assert_eq!(capabilities.tools().count(), 1);
            assert!(Arc::ptr_eq(capabilities.tools().next().unwrap(), &remote));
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
            matches!(error, AshError::Config(message) if message.contains("missing") && !message.contains("\"remote\""))
        );
    }

    #[test]
    fn profile_filtering_does_not_reenable_unselected_base_or_source_tools() {
        let agent = agent().pushing_tools([tool("explicit", "explicit")]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(ExtensionKind::Mcp, vec![tool("remote", "remote")])],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["explicit"]
        );
    }

    #[test]
    fn source_refresh_replaces_executors_and_revokes_tools_without_reordering_survivors() {
        let agent = Agent::new(ModelId::new("test"), vec![tool("read", "read")]);
        let mut capabilities = Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(
                    ExtensionKind::Mcp,
                    vec![tool("first", "old"), tool("second", "second")],
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        let replacement = tool("first", "new");
        capabilities
            .refresh(
                &agent,
                vec![(
                    ExtensionKind::Mcp,
                    vec![
                        tool("second", "second"),
                        replacement.clone(),
                        tool("third", "third"),
                    ],
                )],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read", "first", "second", "third"]
        );
        assert!(Arc::ptr_eq(
            capabilities.tools().nth(1).unwrap(),
            &replacement
        ));
        capabilities
            .refresh(
                &agent,
                vec![(ExtensionKind::Mcp, vec![tool("third", "third")])],
                &EffectiveContext::default(),
            )
            .unwrap();
        assert_eq!(
            capabilities
                .tools()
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
        let context = EffectiveContext::from_iter(updates.iter());
        capabilities
            .refresh(
                &agent,
                vec![(ExtensionKind::Mcp, vec![tool("remote", "old")])],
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
                vec![(ExtensionKind::Mcp, vec![replacement.clone()])],
                &context,
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            capabilities.tools().next().unwrap(),
            &replacement
        ));
        capabilities
            .refresh(&agent, vec![(ExtensionKind::Mcp, vec![])], &context)
            .unwrap();
        assert!(capabilities.tools().next().is_none());
        capabilities
            .refresh(
                &agent,
                vec![(ExtensionKind::Mcp, vec![replacement.clone()])],
                &context,
            )
            .unwrap();
        assert!(Arc::ptr_eq(
            capabilities.tools().next().unwrap(),
            &replacement
        ));
    }

    #[test]
    fn refreshing_loaded_and_active_skills_preserves_tool_definition_order() {
        let agent = agent();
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
        let context = EffectiveContext::from_iter(updates.iter());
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
    fn loaded_skills_without_initial_tools_receive_updated_catalog_capabilities() {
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
        let context = EffectiveContext::from_iter(updates.iter());
        capabilities.refresh(&agent, vec![], &context).unwrap();
        assert_eq!(
            capabilities
                .tools()
                .map(|tool| tool.name())
                .collect::<Vec<_>>(),
            ["read"]
        );
        let mut fresh = Capabilities::new(&agent);
        fresh.refresh(&agent, vec![], &context).unwrap();
        assert!(fresh.tools().next().is_none());
    }
}
