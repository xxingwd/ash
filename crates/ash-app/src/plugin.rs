//! App-scoped plugins contribute normal tools and preparation sources. Only
//! the host can turn an idle decision into a new execution.
use crate::{session_publication::ExecutionOutcome, storage::Store, AppConfig};
use ash_core::{AshError, Extension, SessionId, Tool};
use futures::future::BoxFuture;
use std::{
    any::{Any, TypeId},
    collections::{BTreeMap, HashMap},
    future::Future,
    path::Path,
    sync::Arc,
};

#[cfg(target_os = "linux")]
pub use crate::agent_terminal::Terminal;
pub use crate::extensions::{WebFetch, Workspace};
pub use crate::host_tools::{Collaboration, Jobs};
pub use crate::schedules::Schedules;
pub use crate::storage::project_agents::{
    GrantedProject, ProjectAgent, ProjectSubmission, Projects,
};
pub use crate::worktree::WorktreeProvider;

#[async_trait::async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;

    fn setup(&mut self, _ctx: &mut Context<'_>) -> Result<(), AshError> {
        Ok(())
    }

    /// Runs in the admitted execution worker. Stop may drop this future.
    async fn prepare(&self, _ctx: &mut Execution<'_>) -> Result<(), AshError> {
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), AshError> {
        Ok(())
    }
}

type IdleHandler = Box<
    dyn Fn(IdleContext) -> BoxFuture<'static, Result<Option<Continuation>, AshError>> + Send + Sync,
>;

#[derive(Default)]
pub(crate) struct Contributions {
    pub tools: Vec<Arc<dyn Tool>>,
    pub extensions: Vec<Arc<dyn Extension>>,
    pub idle: Vec<(&'static str, IdleHandler)>,
    pub refresh: Vec<Box<dyn Fn(Refresh) + Send + Sync>>,
    pub project_reports: Vec<&'static str>,
    pub worktrees: Option<crate::worktree::Worktrees>,
    pub bot_tools: Vec<&'static str>,
    pub schedules: Option<crate::schedules::SchedulePolicy>,
}

#[derive(Clone, Copy)]
pub(crate) enum Refresh {
    Skills,
    Mcp,
}

pub struct Context<'a> {
    pub(crate) config: &'a AppConfig,
    pub(crate) sources: &'a mut Contributions,
    pub(crate) storage: Storage,
    pub(crate) bot_root: bool,
}

impl Context<'_> {
    /// Register the sole provider for independent session working directories.
    pub fn worktrees(&mut self, provider: Arc<dyn WorktreeProvider>) -> Result<(), AshError> {
        if self.sources.worktrees.is_some() {
            return Err(AshError::Config("duplicate worktree provider".into()));
        }
        self.sources.worktrees = Some(crate::worktree::Worktrees::new(
            provider,
            self.config.data_dir.clone(),
        ));
        Ok(())
    }

    /// Request a terminal Followup for each independent root assignment submitted
    /// by this plugin. Unrelated user turns never acquire a return route.
    pub fn enable_project_reports(&mut self) {
        self.sources.project_reports.push(self.storage.name);
    }

    /// Opt this trusted plugin into Bot root preparation. These extra tool names
    /// extend only the live host's Bot profile, never its stored configuration.
    pub fn enable_for_bot(&mut self, tools: &[&'static str]) {
        self.bot_root = true;
        self.sources.bot_tools.extend_from_slice(tools);
    }

    pub fn tool(&mut self, tool: Arc<dyn Tool>) {
        self.sources.tools.push(tool);
    }

    pub fn extension(&mut self, source: Arc<dyn Extension>) {
        self.sources.extensions.push(source);
    }

    /// Register an idle decision. Only subscribers incur snapshot reads.
    pub fn on_idle<F, Fut>(&mut self, handler: F)
    where
        F: Fn(IdleContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<Continuation>, AshError>> + Send + 'static,
    {
        self.sources.idle.push((
            self.storage.name,
            Box::new(move |ctx| Box::pin(handler(ctx))),
        ));
    }

    /// Persistent records shared across all sessions of this plugin.
    pub fn storage(&self) -> Storage {
        self.storage.clone()
    }
}

/// Capabilities bound to the current execution. The host retains admission authority.
pub struct Execution<'a> {
    pub(crate) worktrees: Option<&'a crate::worktree::Worktrees>,
    pub(crate) name: &'static str,
    pub(crate) states: &'a SessionStates,
    pub(crate) cancellation: &'a ash_core::CancellationToken,
    pub(crate) binding: &'a crate::host_tools::Binding,
    pub(crate) config: &'a AppConfig,
    pub(crate) directory: Option<&'a Path>,
    pub(crate) tools: &'a mut Vec<Arc<dyn Tool>>,
    pub(crate) extensions: &'a mut Vec<Arc<dyn Extension>>,
    pub(crate) profile: Option<&'a ash_agent::Profile>,
    pub(crate) bot: bool,
}

impl Execution<'_> {
    /// A capability tied to this execution. Grants and targets are checked at use.
    pub fn projects(&self) -> Option<Projects> {
        (self.bot && self.root_id() == self.session_id())
            .then(|| Projects::new(self.binding.clone(), self.name, self.worktrees.cloned()))
    }

    pub fn session_id(&self) -> SessionId {
        self.binding.source.scope.session_id
    }

    pub fn branch_id(&self) -> ash_core::BranchId {
        self.binding.source.scope.branch_id
    }

    pub fn root_id(&self) -> SessionId {
        self.binding.root
    }

    /// Records private to this session, including when the caller is the root.
    pub fn session(&self) -> Storage {
        Storage::bound(self, false)
    }

    /// Records shared by the root and its children.
    pub fn root(&self) -> Storage {
        Storage::bound(self, true)
    }

    /// The owner drops its reference when the live session is unloaded.
    pub fn state<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        self.states.get(self.name)
    }

    pub fn profile(&self) -> Option<&ash_agent::Profile> {
        self.profile
    }

    pub fn is_bot(&self) -> bool {
        self.bot
    }

    pub fn working_directory(&self) -> Result<&Path, AshError> {
        self.directory.ok_or(ash_core::AppError::Forbidden.into())
    }

    pub fn tool(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }

    pub fn extension(&mut self, source: Arc<dyn Extension>) {
        self.extensions.push(source);
    }
}

type StateMap = HashMap<(&'static str, TypeId), Arc<dyn Any + Send + Sync>>;

#[derive(Default, Clone)]
pub(crate) struct SessionStates(Arc<parking_lot::Mutex<StateMap>>);

impl SessionStates {
    fn get<T: Default + Send + Sync + 'static>(&self, plugin: &'static str) -> Arc<T> {
        let key = (plugin, TypeId::of::<T>());
        let existing = self.0.lock().get(&key).cloned();
        let state = existing.unwrap_or_else(|| {
            let state = Arc::new(T::default());
            self.0.lock().entry(key).or_insert(state).clone()
        });
        state
            .downcast()
            .expect("state keyed by its concrete TypeId")
    }
}

#[derive(Clone)]
pub(crate) struct Access {
    pub scope: crate::session_publication::BranchScope,
    pub root: SessionId,
    pub turn: ash_core::TurnId,
    pub cancellation: ash_core::CancellationToken,
    pub shared: bool,
}

/// A plugin namespace bound by the host, never selected by a caller-supplied id.
#[derive(Clone)]
pub struct Storage {
    pub(crate) store: Store,
    pub(crate) name: &'static str,
    pub(crate) access: Option<Access>,
}

impl Storage {
    fn bound(ctx: &Execution<'_>, shared: bool) -> Self {
        Self {
            store: ctx.binding.store.clone(),
            name: ctx.name,
            access: Some(Access {
                scope: ctx.binding.source.scope,
                root: ctx.root_id(),
                turn: ctx.binding.execution.0.into(),
                cancellation: ctx.cancellation.clone(),
                shared,
            }),
        }
    }

    /// Narrow an execution handle to a single cancellable tool call.
    pub fn for_tool(mut self, ctx: &ash_core::ToolContext) -> Result<Self, AshError> {
        let access = self.access.as_mut().ok_or(ash_core::AppError::Forbidden)?;
        if ctx.session_id != access.scope.session_id || ctx.turn_id != access.turn {
            return Err(ash_core::AppError::Forbidden.into());
        }
        access.cancellation = ctx.cancellation.clone();
        Ok(self)
    }
}

pub struct Snapshot {
    pub(crate) version: Option<(i64, i64)>,
    pub(crate) records: BTreeMap<String, String>,
}

impl Snapshot {
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.records.keys().map(String::as_str)
    }

    /// Decode all records in ascending key order.
    pub fn values<T: serde::de::DeserializeOwned>(&self) -> Result<Vec<T>, AshError> {
        self.records
            .values()
            .map(|body| serde_json::from_str(body).map_err(crate::storage::db))
            .collect()
    }

    pub fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>, AshError> {
        self.records
            .get(key)
            .map(|body| serde_json::from_str(body))
            .transpose()
            .map_err(crate::storage::db)
    }
}

pub struct IdleContext {
    pub session_id: SessionId,
    pub reason: IdleReason,
    /// Consecutive automatic continuations since the last ordinary input.
    pub attempt: u8,
    pub branch_id: ash_core::BranchId,
    pub session: Snapshot,
    pub root: Snapshot,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleReason {
    Finished(ExecutionOutcome),
    Recovered,
    Resumed,
}

pub struct Continuation(pub String);

impl Continuation {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

pub(crate) async fn shutdown(plugins: &[Box<dyn Plugin>]) -> Result<(), AshError> {
    let mut result = Ok(());
    for plugin in plugins.iter().rev() {
        if let Err(error) = plugin.shutdown().await {
            tracing::error!(plugin=plugin.name(), %error, "plugin shutdown failed");
            result = Err(error);
        }
    }
    result
}
