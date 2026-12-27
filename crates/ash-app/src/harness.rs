//! Host capabilities are selected separately from a session's durable AgentConfig.
use crate::{
    host_tools::{Binding, Endpoint},
    plugin::{self, Contributions, IdleReason, Plugin, Refresh},
    runtime::Queued,
    session_publication::BranchScope,
    storage::{Result, Store},
    AppConfig,
};
use ash_agent::{Agent, AgentConfig, PromptContext, ToolMode};
use ash_core::{AshError, Extension, Tool};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

/// Build one host per App. Reopening a data directory requires registering its plugins again.
pub struct Harness {
    pub(crate) settings: bool,
    tool_mode: ToolMode,
    plugins: Vec<Box<dyn Plugin>>,
    bot_plugins: Vec<usize>,
    pub(crate) sources: Contributions,
}

impl Default for Harness {
    fn default() -> Self {
        let host = Self::new()
            .with_settings()
            .plugin(plugin::Collaboration)
            .plugin(plugin::Workspace::default())
            .plugin(plugin::WebFetch)
            .plugin(plugin::Schedules::default());
        #[cfg(target_os = "linux")]
        let host = host.plugin(plugin::Terminal);
        host
    }
}

impl Harness {
    pub(crate) fn extend_bot_tools(&self, tools: &mut Vec<String>) {
        tools.extend(self.sources.bot_tools.iter().map(|name| (*name).to_owned()));
    }

    /// Empty host with the working directory environment and no optional capabilities.
    pub fn new() -> Self {
        Self {
            settings: false,
            tool_mode: ToolMode::Direct,
            plugins: vec![],
            bot_plugins: vec![],
            sources: Contributions::default(),
        }
    }

    /// Use the configured role and model preferences when creating sessions.
    #[must_use]
    pub fn with_settings(mut self) -> Self {
        self.settings = true;
        self
    }

    #[must_use]
    pub fn plugin(mut self, plugin: impl Plugin + 'static) -> Self {
        self.plugins.push(Box::new(plugin));
        self
    }

    pub(crate) async fn initialize(
        &mut self,
        store: &Store,
        config: &AppConfig,
        route: Arc<str>,
    ) -> Result<()> {
        let mut names = std::collections::HashSet::new();
        for plugin in &self.plugins {
            let name = plugin.name();
            if name.trim().is_empty() || !names.insert(name) {
                return Err(AshError::Config(
                    format!("empty or duplicate plugin name: {name:?}").into(),
                ));
            }
        }
        for (index, plugin) in self.plugins.iter_mut().enumerate() {
            let mut ctx = plugin::Context {
                config,
                sources: &mut self.sources,
                storage: plugin::Storage {
                    store: store.clone(),
                    name: plugin.name(),
                    access: None,
                },
                bot_root: false,
            };
            if let Err(error) = plugin.setup(&mut ctx) {
                let _ = plugin::shutdown(&self.plugins[..=index]).await;
                return Err(error);
            }
            if ctx.bot_root {
                self.bot_plugins.push(index);
            }
        }
        if let Err(error) = self.recover(store, route).await {
            let _ = plugin::shutdown(&self.plugins).await;
            return Err(error);
        }
        Ok(())
    }

    async fn recover(&self, store: &Store, route: Arc<str>) -> Result<()> {
        for pending in store
            .initialize_with_reports(route, self.sources.project_reports.clone())
            .await?
        {
            self.decide_idle(
                store,
                pending.scope,
                pending.reason,
                pending.attempt,
                Some(pending.execution),
            )
            .await?;
            store.complete_idle(pending.execution).await?;
        }
        Ok(())
    }

    #[must_use]
    pub fn with_tool_mode(mut self, mode: ToolMode) -> Self {
        self.tool_mode = mode;
        self
    }

    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.sources.tools.extend(tools);
        self
    }

    #[must_use]
    pub fn with_extensions(mut self, extensions: Vec<Arc<dyn Extension>>) -> Self {
        self.sources.extensions.extend(extensions);
        self
    }

    /// Called outside the scheduler and SQLite writer.
    pub(crate) async fn decide_idle(
        &self,
        store: &Store,
        scope: BranchScope,
        reason: IdleReason,
        attempt: u8,
        execution: Option<crate::session_publication::ExecutionId>,
    ) -> Result<()> {
        let handlers = &self.sources.idle;
        if handlers.is_empty() {
            return Ok(());
        }
        let names = handlers.iter().map(|(name, _)| *name).collect();
        let snapshots = store
            .idle_snapshots(scope, execution, names, attempt)
            .await?;
        for ((name, handler), (guard, [session, root])) in handlers.iter().zip(snapshots) {
            let ctx = plugin::IdleContext {
                session_id: scope.session_id,
                reason,
                attempt,
                branch_id: scope.branch_id,
                session,
                root,
            };
            let decision = tokio::time::timeout(std::time::Duration::from_secs(10), handler(ctx))
                .await
                .map_err(|_| {
                    AshError::Config(format!("plugin {name} idle hook timed out").into())
                })??;
            if let Some(plugin::Continuation(text)) = decision {
                return store.enqueue_plugin(guard, text).await;
            }
        }
        Ok(())
    }
}

pub(crate) struct Resources {
    pub config: Arc<AppConfig>,
    pub(crate) host: Harness,
    pub(crate) endpoint: Endpoint,
    pub(crate) extension_settings: Arc<tokio::sync::Mutex<bool>>,
}

impl Resources {
    pub fn new(
        config: Arc<AppConfig>,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        host: Harness,
    ) -> Self {
        Self {
            config,
            host,
            endpoint: Endpoint { sender, bytes },
            extension_settings: Default::default(),
        }
    }

    pub(crate) async fn prepare(
        &self,
        binding: Binding,
        mut config: AgentConfig,
        workspace: crate::storage::workspaces::ExecutionWorkspace,
        admitted: &crate::execution::AdmittedText,
    ) -> Result<Agent> {
        let bot = workspace.bot;
        let directory = workspace
            .directory(self.host.sources.worktrees.as_ref())
            .await?;
        let bot_root = bot && binding.root == binding.source.scope.session_id;
        if bot_root && !self.host.sources.bot_tools.is_empty() {
            let profile = config
                .profile
                .as_ref()
                .ok_or(ash_core::AppError::Forbidden)?;
            let mut tools = profile
                .tools()
                .ok_or(ash_core::AppError::Forbidden)?
                .to_vec();
            self.host.extend_bot_tools(&mut tools);
            config.profile = Some(ash_agent::Profile::explicit(
                profile.name(),
                profile.description().to_owned(),
                profile.instructions().to_owned(),
                tools,
                profile
                    .skills()
                    .ok_or(ash_core::AppError::Forbidden)?
                    .to_vec(),
                profile
                    .mcp_servers()
                    .ok_or(ash_core::AppError::Forbidden)?
                    .to_vec(),
            )?);
        }
        let prompt = if bot_root {
            None
        } else {
            Some(
                tokio::task::spawn_blocking(move || PromptContext::load(&directory))
                    .await
                    .map_err(|error| AshError::Config(error.into()))??,
            )
        };
        let mut tools = Vec::new();
        let mut extensions = Vec::new();
        for (index, plugin) in self.host.plugins.iter().enumerate() {
            if bot_root && !self.host.bot_plugins.contains(&index) {
                continue;
            }
            plugin
                .prepare(&mut plugin::Execution {
                    worktrees: self.host.sources.worktrees.as_ref(),
                    name: plugin.name(),
                    states: &admitted.states,
                    cancellation: &admitted.cancellation,
                    binding: &binding,
                    config: &self.config,
                    profile: config.profile.as_ref(),
                    bot,
                    directory: prompt.as_ref().map(PromptContext::working_directory),
                    tools: &mut tools,
                    extensions: &mut extensions,
                })
                .await?;
        }
        if !bot_root {
            tools.extend(self.host.sources.tools.iter().cloned());
            extensions.extend(self.host.sources.extensions.iter().cloned());
        }
        let agent = Agent::from_config(config, tools).with_extensions(extensions);
        Ok(match prompt {
            Some(prompt) => agent
                .with_tool_mode(self.host.tool_mode)
                .with_prompt_context(prompt),
            None => agent,
        })
    }

    pub(crate) fn refresh(&self, change: Refresh) {
        for notify in &self.host.sources.refresh {
            notify(change);
        }
    }

    pub async fn close(&self) -> Result<()> {
        *self.extension_settings.lock().await = true;
        plugin::shutdown(&self.host.plugins).await
    }
}
