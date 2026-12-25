//! App-scoped plugins contribute normal tools and preparation sources. Only
//! the host can turn an idle decision into a new execution.
use crate::{session_publication::ExecutionOutcome, storage::Store};
use ash_core::{AshError, Extension, SessionId, Tool};
use std::sync::Arc;

#[async_trait::async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &'static str;
    fn setup(&self, ctx: &mut Context<'_>) -> Result<(), AshError>;

    /// Invoked outside the writer. The decision may be discarded if work arrives.
    async fn on_idle(&self, _ctx: &IdleContext) -> Result<Option<Continuation>, AshError> {
        Ok(None)
    }

    async fn shutdown(&self) -> Result<(), AshError> {
        Ok(())
    }
}

pub(crate) type ProfileSource =
    Arc<dyn Fn(Option<&ash_agent::Profile>) -> Arc<dyn Extension> + Send + Sync>;

pub struct Context<'a> {
    pub(crate) scoped: &'a mut Vec<ProfileSource>,
    pub(crate) tools: &'a mut Vec<Arc<dyn Tool>>,
    pub(crate) extensions: &'a mut Vec<Arc<dyn Extension>>,
    pub(crate) storage: Storage,
}

impl Context<'_> {
    pub fn tool(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }
    pub fn extension(&mut self, source: Arc<dyn Extension>) {
        self.extensions.push(source);
    }
    /// Construct execution-local caches with the selected profile.
    pub fn profile_extension(
        &mut self,
        source: impl Fn(Option<&ash_agent::Profile>) -> Arc<dyn Extension> + Send + Sync + 'static,
    ) {
        self.scoped.push(Arc::new(source));
    }

    pub fn storage(&self) -> Storage {
        self.storage.clone()
    }
}

/// One revisioned JSON document per plugin and collaboration root.
#[derive(Clone)]
pub struct Storage {
    pub(crate) store: Store,
    pub(crate) name: &'static str,
}

pub struct Snapshot {
    pub root: SessionId,
    /// Selected branch of the calling session at read time.
    pub branch_id: ash_core::BranchId,
    pub revision: u64,
    pub(crate) body: Option<String>,
}

impl Snapshot {
    pub fn decode<T: serde::de::DeserializeOwned>(&self) -> Result<Option<T>, AshError> {
        self.body
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(crate::storage::db)
    }
}

pub struct IdleContext {
    pub session_id: SessionId,
    pub reason: IdleReason,
    /// Consecutive automatic continuations since the last ordinary input.
    pub attempt: u8,
    pub state: Snapshot,
    pub(crate) next_position: u64,
    pub(crate) queue_version: u64,
}

#[derive(Clone, Copy, Debug)]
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

pub(crate) async fn shutdown(plugins: &[Arc<dyn Plugin>]) -> Result<(), AshError> {
    let mut result = Ok(());
    for plugin in plugins.iter().rev() {
        if let Err(error) = plugin.shutdown().await {
            tracing::error!(plugin=plugin.name(), %error, "plugin shutdown failed");
            result = Err(error);
        }
    }
    result
}
