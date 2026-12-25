//! Host-owned runtime capabilities, separate from a Session's durable AgentConfig.
use crate::{
    plugin::{self, IdleReason, Plugin},
    runtime::Queued,
    session_publication::BranchScope,
    storage::{Result, Store},
    AppConfig,
};
use ash_agent::{Profile, ToolMode};
use ash_core::{Extension, Tool};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

/// Trusted runtime resources for one App, not a serializable agent definition.
///
/// The default preserves file tools, Instructions, Skills, MCP and Collaboration.
/// A custom harness installs only supplied tools/extensions. Both retain the
/// project's working-directory Environment and the same execution/confirmation loop.
/// Session definitions remain complete AgentConfig snapshots; reopen must supply
/// the capabilities they reference again. Strict profiles reject missing tools.
#[derive(Clone)]
pub struct Harness {
    pub(crate) builtins: bool,
    workspace: Option<Arc<Workspace>>,
    tool_mode: ToolMode,
    tools: Vec<Arc<dyn Tool>>,
    extensions: Vec<Arc<dyn Extension>>,
    scoped: Vec<plugin::ProfileSource>,
    pub(crate) plugins: Vec<Arc<dyn Plugin>>,
}

impl Default for Harness {
    fn default() -> Self {
        Self {
            builtins: true,
            tool_mode: ToolMode::Direct,
            tools: Vec::new(),
            extensions: Vec::new(),
            plugins: vec![],
            workspace: None,
            scoped: vec![],
        }
    }
}

impl Harness {
    /// Use explicit capabilities without loading product Instructions/Skills/MCP
    /// settings or granting built-in file/collaboration tools.
    pub fn custom(tools: Vec<Arc<dyn Tool>>, extensions: Vec<Arc<dyn Extension>>) -> Self {
        Self {
            builtins: false,
            tool_mode: ToolMode::Direct,
            tools,
            extensions,
            plugins: vec![],
            workspace: None,
            scoped: vec![],
        }
    }

    #[must_use]
    pub fn with_plugin(mut self, plugin: impl Plugin + 'static) -> Self {
        self.plugins.push(Arc::new(plugin));
        self
    }

    pub(crate) async fn setup(&mut self, store: &Store, config: &AppConfig) -> Result<()> {
        if self.builtins {
            let config = Arc::new(config.clone());
            let workspace = Arc::new(Workspace {
                mcp: Arc::new(crate::extensions::Mcp::new(config.clone())),
                skills: Arc::new(crate::extensions::Skills::new(config)),
            });
            self.plugins.insert(0, workspace.clone());
            self.workspace = Some(workspace);
        }
        let mut names = std::collections::HashSet::new();
        for plugin in &self.plugins {
            if plugin.name().trim().is_empty() || !names.insert(plugin.name()) {
                return Err(ash_core::AshError::Config(
                    "empty or duplicate plugin name".into(),
                ));
            }
        }
        for (index, plugin) in self.plugins.iter().enumerate() {
            let mut ctx = plugin::Context {
                tools: &mut self.tools,
                scoped: &mut self.scoped,
                extensions: &mut self.extensions,
                storage: plugin::Storage {
                    store: store.clone(),
                    name: plugin.name(),
                },
            };
            if let Err(error) = plugin.setup(&mut ctx) {
                let _ = plugin::shutdown(&self.plugins[..=index]).await;
                return Err(error);
            }
        }
        Ok(())
    }

    /// Choose tool exposure for executions built from this harness.
    #[must_use]
    pub fn with_tool_mode(mut self, mode: ToolMode) -> Self {
        self.tool_mode = mode;
        self
    }

    /// Add host capabilities; Profile tool selection still applies during preparation.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.tools.extend(tools);
        self
    }

    /// Add preparation sources with the existing Extension refresh/cancellation contract.
    #[must_use]
    pub fn with_extensions(mut self, extensions: Vec<Arc<dyn Extension>>) -> Self {
        self.extensions.extend(extensions);
        self
    }
}

struct Workspace {
    mcp: Arc<crate::extensions::Mcp>,
    skills: Arc<crate::extensions::Skills>,
}

#[async_trait::async_trait]
impl Plugin for Workspace {
    fn name(&self) -> &'static str {
        "workspace"
    }

    fn setup(&self, ctx: &mut plugin::Context<'_>) -> Result<()> {
        let skills = self.skills.clone();
        let mcp = self.mcp.clone();
        ctx.profile_extension(|_| Arc::new(ash_agent::Instructions::workspace()));
        ctx.profile_extension(move |profile| Arc::new(skills.with_profile(profile)));
        ctx.profile_extension(move |profile| Arc::new(mcp.with_profile(profile)));
        Ok(())
    }
    async fn shutdown(&self) -> Result<()> {
        self.mcp.close().await;
        Ok(())
    }
}

pub(crate) struct Resources {
    pub config: Arc<AppConfig>,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    workspace: Option<Arc<Workspace>>,
    pub(crate) extension_settings: Arc<tokio::sync::Mutex<bool>>,
    tool_mode: ToolMode,
    tools: Vec<Arc<dyn Tool>>,
    extensions: Vec<Arc<dyn Extension>>,
    scoped: Vec<plugin::ProfileSource>,
    pub(crate) plugins: Vec<Arc<dyn Plugin>>,
}

impl Resources {
    pub fn new(
        config: Arc<AppConfig>,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        harness: Harness,
    ) -> Self {
        let Harness {
            workspace,
            scoped,
            builtins: _,
            tool_mode,
            tools,
            extensions,
            plugins,
        } = harness;
        Self {
            config,
            sender,
            bytes,
            workspace,
            scoped,
            extension_settings: Default::default(),
            tool_mode,
            tools,
            extensions,
            plugins,
        }
    }

    pub(crate) fn host_tool_endpoint(&self) -> crate::host_tools::Endpoint {
        crate::host_tools::Endpoint {
            sender: self.sender.clone(),
            bytes: self.bytes.clone(),
        }
    }

    pub(crate) fn has_builtin_extensions(&self) -> bool {
        self.workspace.is_some()
    }

    pub(crate) async fn item_sources(
        &self,
        profile: Option<&Profile>,
        directory: std::path::PathBuf,
        #[cfg(target_os = "linux")] store: &crate::storage::Store,
    ) -> crate::storage::Result<crate::execution::ConfiguredSources> {
        let builtins = self.has_builtin_extensions();
        let (prompt, mut tools) =
            tokio::task::spawn_blocking(move || -> crate::storage::Result<_> {
                let prompt = ash_agent::PromptContext::load(&directory)?;
                let tools = if builtins {
                    ash_tools::tools(directory)?
                } else {
                    Vec::new()
                };
                Ok((prompt, tools))
            })
            .await
            .map_err(|error| ash_core::AshError::Config(error.into()))??;
        let mut extensions: Vec<Arc<dyn Extension>> = Vec::new();
        #[cfg(target_os = "linux")]
        if builtins
            && profile.and_then(Profile::tools).is_none_or(|names| {
                names
                    .iter()
                    .any(|name| crate::agent_terminal::NAMES.contains(&name.as_str()))
            })
        {
            extensions.push(Arc::new(
                crate::agent_terminal::AgentTerminalExtension::new(
                    store.clone(),
                    prompt.working_directory().to_path_buf(),
                    &self.config.data_dir,
                ),
            ));
        }
        extensions.extend(self.scoped.iter().map(|source| source(profile)));
        extensions.extend(self.extensions.iter().cloned());
        tools.extend(self.tools.iter().cloned());
        Ok(crate::execution::ConfiguredSources {
            prompt,
            tool_mode: self.tool_mode,
            extensions,
            tools,
        })
    }

    pub fn refresh_skills(&self) {
        if let Some(builtins) = &self.workspace {
            builtins.skills.refresh();
        }
    }

    pub fn refresh_mcp(&self) {
        if let Some(builtins) = &self.workspace {
            builtins.mcp.refresh();
        }
    }

    pub async fn close(&self) -> Result<()> {
        *self.extension_settings.lock().await = true;
        plugin::shutdown(&self.plugins).await
    }
}

// Run in the finishing worker, never in the scheduler or SQLite writer.
pub(crate) async fn on_idle(
    plugins: &[Arc<dyn Plugin>],
    store: &Store,
    scope: BranchScope,
    reason: IdleReason,
    attempt: u8,
) -> Result<()> {
    if plugins.is_empty() {
        return Ok(());
    }
    let names = plugins.iter().map(|p| p.name()).collect();
    let snapshots = store.idle_snapshots(scope, names, reason, attempt).await?;
    for (plugin, ctx) in plugins.iter().zip(snapshots) {
        let name = plugin.name();
        let decision =
            tokio::time::timeout(std::time::Duration::from_secs(10), plugin.on_idle(&ctx))
                .await
                .map_err(|_| {
                    ash_core::AshError::Config(format!("plugin {name} idle hook timed out").into())
                })??;
        if let Some(plugin::Continuation(text)) = decision {
            return store.enqueue_plugin(scope, name, ctx, text).await;
        }
    }
    Ok(())
}
