use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ash_core::{
    AshError, EffectiveContext, Tool, ToolContribution, ToolDefinition, ToolEffect, ToolError,
    ToolOutput, ToolPolicy, ToolPreview,
};
use serde_json::Value;

use crate::{mcp_discovery, Agent, Profile, ToolMode};

/// Tools and skill activations owned by one execution, never shared with Agent definitions.
#[derive(Clone)]
pub(crate) struct Capabilities {
    mode: ToolMode,
    source_tools: BTreeMap<String, ToolContribution>,
    loaded_skills: BTreeSet<String>,
    catalog: Vec<SelectedTool>,
    gateway: Option<Arc<McpGateway>>,
}

impl ToolMode {
    fn allows_direct(self) -> bool {
        matches!(self, Self::Direct | Self::CodeMode)
    }

    fn allows_scripts(self) -> bool {
        matches!(self, Self::CodeMode | Self::CodeModeOnly)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Caller {
    Model,
    Script,
}

#[derive(Clone)]
struct SelectedTool {
    tool: Arc<dyn Tool>,
    policy: ToolPolicy,
}

/// Only the model needs discovery. Both gateway entries share the targets
/// that scripts address directly in the same capability snapshot.
pub(crate) struct McpGateway {
    search: Arc<dyn Tool>,
    call: ToolDefinition,
    targets: Arc<[Arc<dyn Tool>]>,
}

impl McpGateway {
    fn entries(&self) -> [ToolEntry<'_>; 2] {
        [
            ToolEntry::Tool(self.search.as_ref()),
            ToolEntry::McpCall(self),
        ]
    }

    pub(crate) fn resolve(&self, input: Value) -> Result<(&dyn Tool, Value), ToolError> {
        mcp_discovery::resolve_call(self.targets.iter(), input)
    }

    fn new(selected: &[SelectedTool]) -> Result<Self, ToolError> {
        let targets: Arc<[_]> = selected
            .iter()
            .filter(|item| item.policy == ToolPolicy::Mcp)
            .map(|item| item.tool.clone())
            .collect();
        Ok(Self {
            search: mcp_discovery::search_tool(targets.clone())?,
            call: mcp_discovery::call_definition()?,
            targets,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ToolEntry<'a> {
    Tool(&'a dyn Tool),
    McpCall(&'a McpGateway),
    Script,
}

impl<'a> ToolEntry<'a> {
    fn name(self) -> &'a str {
        match self {
            Self::Tool(tool) => tool.name(),
            Self::McpCall(gateway) => &gateway.call.name,
            Self::Script => ash_code_mode::NAME,
        }
    }

    fn definition(self) -> ToolDefinition {
        match self {
            Self::Tool(tool) => tool.definition(),
            Self::McpCall(gateway) => gateway.call.clone(),
            Self::Script => ash_code_mode::definition(),
        }
    }

    pub(crate) fn preview(&self, input: &Value) -> ToolPreview {
        match self {
            Self::Tool(tool) => tool.preview(input),
            Self::McpCall(_) => mcp_discovery::call_preview(input),
            Self::Script => ToolPreview::generic(input),
        }
        .bounded()
    }

    pub(crate) fn finish_preview(&self, preview: &mut ToolPreview, output: &ToolOutput) {
        match self {
            Self::Tool(tool) => tool.finish_preview(preview, output),
            Self::McpCall(_) | Self::Script => preview.changes = output.changes,
        }
        *preview = std::mem::take(preview).bounded();
    }
}

impl Capabilities {
    pub(crate) fn new(agent: &Agent) -> Self {
        let catalog = Self::base_tools(agent)
            .into_iter()
            .map(|tool| SelectedTool {
                tool,
                policy: ToolPolicy::Selected,
            })
            .collect();
        Self {
            source_tools: BTreeMap::new(),
            mode: agent.tool_mode,
            loaded_skills: BTreeSet::new(),
            catalog,
            gateway: None,
        }
    }

    fn base_tools(agent: &Agent) -> Vec<Arc<dyn Tool>> {
        agent.config.profile.as_ref().map_or_else(
            || agent.catalog.clone(),
            |profile| profile.available_tools(&agent.catalog),
        )
    }

    fn select_profile(
        &self,
        agent: &Agent,
        profile: &Profile,
        available: &mut Vec<SelectedTool>,
    ) -> Result<(), AshError> {
        let names = profile.tools();
        if let Some(names) = names {
            let unknown = names
                .iter()
                .filter(|name| {
                    !available
                        .iter()
                        .any(|item| item.tool.name() == name.as_str())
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
        available.retain(|item| match item.policy {
            ToolPolicy::Mcp => Self::mcp_selected(profile),
            ToolPolicy::Skill => Self::skills_selected(profile),
            ToolPolicy::Selected => {
                names.is_none_or(|names| names.iter().any(|name| name == item.tool.name()))
            }
        });
        Ok(())
    }

    fn skills_selected(profile: &Profile) -> bool {
        profile.skills().is_none_or(|names| !names.is_empty())
    }

    fn mcp_selected(profile: &Profile) -> bool {
        profile.mcp_servers().is_none_or(|names| !names.is_empty())
    }

    fn available<'a>(
        &'a self,
        agent: &'a Agent,
    ) -> impl Iterator<Item = (&'a Arc<dyn Tool>, ToolPolicy)> {
        agent
            .catalog
            .iter()
            .map(|tool| (tool, ToolPolicy::Selected))
            .chain(
                self.source_tools
                    .values()
                    .flat_map(|source| source.tools.iter().map(|tool| (tool, source.policy))),
            )
    }

    pub(crate) fn refresh(
        &mut self,
        agent: &Agent,
        refreshed: Vec<(String, ToolContribution)>,
        context: &EffectiveContext,
    ) -> Result<(), AshError> {
        self.source_tools.extend(refreshed);
        let has_mcp = self
            .source_tools
            .values()
            .any(|source| source.policy == ToolPolicy::Mcp);
        let selected = self.select_catalog(agent, has_mcp)?;
        self.gateway = if has_mcp
            && self.mode.allows_direct()
            && agent.config.profile.as_ref().is_none_or(Self::mcp_selected)
        {
            Some(Arc::new(McpGateway::new(&selected)?))
        } else {
            None
        };
        self.catalog = selected;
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
                    .any(|(tool, _)| tool.name() == name.as_str())
            })
        {
            self.validate_tool_name(agent, name)?;
        }
        Ok(())
    }

    fn select_catalog(&self, agent: &Agent, has_mcp: bool) -> Result<Vec<SelectedTool>, AshError> {
        let mut names = BTreeSet::new();
        let mut selected = Vec::new();
        for (tool, policy) in self.available(agent) {
            if self.mode.allows_scripts() && tool.name() == ash_code_mode::NAME {
                return Err(AshError::Config(
                    "reserved Code Mode entry point: exec".into(),
                ));
            }
            if has_mcp && matches!(tool.name(), mcp_discovery::SEARCH | mcp_discovery::CALL) {
                return Err(AshError::Config(
                    format!("reserved MCP entry point: {}", tool.name()).into(),
                ));
            }
            if !names.insert(tool.name()) {
                return Err(AshError::Config(
                    format!("conflicting tool name: {}", tool.name()).into(),
                ));
            }
            selected.push(SelectedTool {
                tool: tool.clone(),
                policy,
            });
        }
        if let Some(profile) = &agent.config.profile {
            self.select_profile(agent, profile, &mut selected)?;
        }
        // Preserve the order of surviving definitions while adopting refreshed executors.
        let previous: BTreeMap<_, _> = self
            .selected_tools()
            .enumerate()
            .map(|(i, tool)| (tool.name(), i))
            .collect();
        selected.sort_by_key(|item| {
            previous
                .get(item.tool.name())
                .copied()
                .unwrap_or(usize::MAX)
        });
        Ok(selected)
    }

    fn validate_tool_name(&self, agent: &Agent, name: &str) -> Result<(), ToolError> {
        if self.selected_tools().any(|tool| tool.name() == name) {
            return Ok(());
        }
        if let Some(profile) = &agent.config.profile {
            if self.available(agent).any(|(tool, _)| tool.name() == name) {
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

    pub(crate) fn selected_tools(&self) -> impl Iterator<Item = &Arc<dyn Tool>> {
        self.catalog.iter().map(|item| &item.tool)
    }

    /// Listing and dispatch both go through this projection.
    fn entries(&self, caller: Caller) -> impl Iterator<Item = ToolEntry<'_>> {
        let selected = match caller {
            Caller::Model if self.mode.allows_direct() => self.catalog.as_slice(),
            Caller::Script if self.mode.allows_scripts() => self.catalog.as_slice(),
            _ => &[],
        };
        let model = matches!(caller, Caller::Model);
        let tools = selected
            .iter()
            .filter(move |item| !model || item.policy != ToolPolicy::Mcp)
            .map(|item| ToolEntry::Tool(item.tool.as_ref()));
        let gateway = self
            .gateway
            .as_deref()
            .filter(|_| model)
            .into_iter()
            .flat_map(McpGateway::entries);
        let script = (model && self.mode.allows_scripts()).then_some(ToolEntry::Script);
        tools.chain(gateway).chain(script)
    }

    pub(crate) fn entry(&self, caller: Caller, name: &str) -> Result<ToolEntry<'_>, ToolError> {
        self.entries(caller)
            .find(|entry| entry.name() == name)
            .ok_or_else(|| {
                if matches!(caller, Caller::Model) && !self.mode.allows_direct() {
                    ToolError::Execution(format!("use exec to call tool: {name}"))
                } else {
                    ToolError::Execution(format!("unknown tool: {name}"))
                }
            })
    }

    pub(crate) fn preview(&self, name: &str, input: &Value) -> ToolPreview {
        self.entry(Caller::Model, name).map_or_else(
            |_| ToolPreview::generic(input),
            |entry| entry.preview(input),
        )
    }

    pub(crate) fn definitions(&self, caller: Caller) -> Vec<ToolDefinition> {
        self.entries(caller).map(ToolEntry::definition).collect()
    }
}

#[cfg(test)]
mod tests;
