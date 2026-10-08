use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, RwLock},
};

use ash_core::{AshError, ModelClient, SessionError, SessionId, SessionIdentity, SessionSummary};

use crate::jsonl::JsonlSessionStore;
use crate::{Agent, AgentConfig, Session, SessionActorState};

type AgentInitializer =
    dyn Fn(&AgentConfig, SessionIdentity) -> Result<Agent, AshError> + Send + Sync;

/// Provider-neutral dependencies and the only entry point for creating sessions.
#[derive(Clone)]
pub struct Runtime {
    model: Arc<dyn ModelClient>,
    initialize: Arc<AgentInitializer>,
    session_store: Arc<JsonlSessionStore>,
    sessions: Arc<RwLock<BTreeMap<SessionId, crate::session::WeakSession>>>,
    activate: Option<Arc<SessionActivator>>,
}

type SessionActivator = dyn Fn(SessionIdentity) -> futures::future::BoxFuture<'static, Result<(), AshError>>
    + Send
    + Sync;

impl Runtime {
    /// Use the embedding application's session directory and agent initializer.
    #[must_use]
    pub fn new(
        model: Arc<dyn ModelClient>,
        session_directory: impl Into<PathBuf>,
        initialize: impl Fn(&AgentConfig, SessionIdentity) -> Result<Agent, AshError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            model,
            initialize: Arc::new(initialize),
            session_store: Arc::new(JsonlSessionStore::new(session_directory)),
            sessions: Arc::new(RwLock::new(BTreeMap::new())),
            activate: None,
        }
    }

    #[must_use]
    pub fn session_directory(&self) -> PathBuf {
        self.session_store.directory().to_path_buf()
    }

    #[must_use]
    pub fn with_activation(
        mut self,
        activate: impl Fn(SessionIdentity) -> futures::future::BoxFuture<'static, Result<(), AshError>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.activate = Some(Arc::new(activate));
        self
    }

    pub(crate) async fn activate(&self, identity: SessionIdentity) -> Result<(), AshError> {
        if let Some(activate) = &self.activate {
            activate(identity).await?;
        }
        Ok(())
    }

    pub(crate) fn register(&self, session: &Session) {
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(|error| error.into_inner());
        sessions.retain(|_, session| {
            session
                .upgrade()
                .is_some_and(|session| !session.is_closed())
        });
        sessions.insert(session.id(), session.downgrade());
    }

    #[must_use]
    pub fn session(&self, id: SessionId) -> Option<Session> {
        self.sessions
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&id)?
            .upgrade()
    }

    /// Use the embedding application's assembly for both new and restored sessions.
    #[must_use]
    pub fn with_initializer(
        mut self,
        initialize: impl Fn(&AgentConfig, SessionIdentity) -> Result<Agent, AshError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.initialize = Arc::new(initialize);
        self
    }

    pub fn initialize(
        &self,
        config: &AgentConfig,
        identity: SessionIdentity,
    ) -> Result<Agent, AshError> {
        (self.initialize)(config, identity)
    }

    /// Initialize filesystem-dependent capabilities off the async worker threads.
    pub(crate) async fn initialize_async(
        &self,
        config: &AgentConfig,
        identity: SessionIdentity,
    ) -> Result<Agent, AshError> {
        let runtime = self.clone();
        let config = config.clone();
        tokio::task::spawn_blocking(move || runtime.initialize(&config, identity))
            .await
            .map_err(|error| {
                std::io::Error::other(format!("agent initialization task failed: {error}"))
            })?
    }

    /// Start a root session without running its initializer on an async worker.
    pub async fn start_async(&self, config: &AgentConfig) -> Result<Session, AshError> {
        let identity = SessionIdentity::root(SessionId::new());
        let agent = self.initialize_async(config, identity).await?;
        Ok(Session::spawn(SessionActorState::with_identity(
            agent,
            self.clone(),
            identity,
        )))
    }

    /// Synchronously initialize a root session. Async callers should use `start_async`.
    pub fn start(&self, config: &AgentConfig) -> Result<Session, AshError> {
        self.start_at(config, SessionIdentity::root(SessionId::new()))
    }

    pub fn start_at(
        &self,
        config: &AgentConfig,
        identity: SessionIdentity,
    ) -> Result<Session, AshError> {
        Ok(Session::spawn(SessionActorState::with_identity(
            self.initialize(config, identity)?,
            self.clone(),
            identity,
        )))
    }

    /// Persist a child identity and configuration before publishing it to collaborators.
    pub async fn create_child(
        &self,
        config: &AgentConfig,
        identity: SessionIdentity,
        title: &ash_core::Input,
    ) -> Result<Session, AshError> {
        if identity.is_root() {
            return Err(AshError::Config("expected child identity".into()));
        }
        let mut state = SessionActorState::with_identity(
            self.initialize_async(config, identity).await?,
            self.clone(),
            identity,
        );
        state.initialize(title).await?;
        Ok(Session::spawn(state))
    }

    /// Open and initialize every child before any restored queue can execute.
    pub async fn restore_children(
        &self,
        identities: &[SessionIdentity],
    ) -> Result<Vec<Session>, AshError> {
        let mut states = Vec::with_capacity(identities.len());
        for &identity in identities {
            let opened = self
                .session_store
                .open(identity.id())
                .await?
                .ok_or_else(|| {
                    AshError::Config(format!("child session {} is missing", identity.id()))
                })?;
            if identity.is_root() || opened.session.identity != identity {
                return Err(AshError::Config("child identity mismatch".into()));
            }
            states.push(SessionActorState::restore(self.clone(), opened).await?);
        }
        Ok(states.into_iter().map(Session::spawn).collect())
    }

    /// Read saved configuration before running the same initialization as `start`.
    pub async fn resume(&self, session_id: SessionId) -> Result<Option<Session>, AshError> {
        let Some(opened) = self.session_store.open(session_id).await? else {
            return Ok(None);
        };
        if !opened.session.identity.is_root() {
            return Err(SessionError::ChildSession.into());
        }
        let identity = opened.session.identity;
        let state = SessionActorState::restore(self.clone(), opened).await?;
        self.activate(identity).await?;
        Ok(Some(Session::spawn(state)))
    }

    /// List resumable root sessions, optionally excluding one session.
    ///
    /// # Errors
    ///
    /// Returns `AshError` when the session store cannot be read.
    pub async fn list_sessions(
        &self,
        excluded: Option<SessionId>,
    ) -> Result<Vec<SessionSummary>, ash_core::AshError> {
        let mut sessions = self.session_store.list_roots().await?;
        if let Some(excluded) = excluded {
            sessions.retain(|summary| summary.session_id != excluded);
        }
        Ok(sessions)
    }

    /// Delete personal JSONL records for a root and its children, including
    /// children whose root has no durable turns. Returns the removed file count.
    /// The collaboration layer must separately remove its coordination state.
    ///
    /// # Errors
    ///
    /// Returns `AshError` when the id belongs to a child session, any session
    /// in the tree is still open, or the store cannot complete the deletion.
    pub async fn delete_session_tree(
        &self,
        root_id: SessionId,
    ) -> Result<usize, ash_core::AshError> {
        self.session_store.delete_tree(root_id).await
    }

    /// Delete a closed child session after its collaboration node is removed.
    pub async fn delete_child_session(
        &self,
        identity: SessionIdentity,
    ) -> Result<(), ash_core::AshError> {
        self.session_store.delete_child(identity).await
    }

    pub(crate) fn model(&self) -> &dyn ModelClient {
        self.model.as_ref()
    }

    pub(crate) fn model_handle(&self) -> Arc<dyn ModelClient> {
        Arc::clone(&self.model)
    }

    pub(crate) fn session_store(&self) -> &JsonlSessionStore {
        self.session_store.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
    use std::sync::Mutex;

    struct ReadyModel;

    impl ModelClient for ReadyModel {
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn async_session_boundaries_keep_initializers_off_the_worker() {
        let directory = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&calls);
        let runtime = Runtime::new(Arc::new(ReadyModel), directory.path(), move |config, _| {
            observed.lock().unwrap().push(std::thread::current().id());
            Agent::new(config.model.clone(), Vec::new()).configure(config)
        });
        let config = Agent::new(ash_core::ModelId::new("test"), Vec::new()).config();
        let root = runtime.start_async(&config).await.unwrap();
        let turn = root.submit("first").await.unwrap().wait().await.unwrap();
        let fork = root.fork_at(turn.id).await.unwrap().unwrap().session;
        fork.close().await.unwrap();
        let child_identity = root.identity().child();
        let child = runtime
            .create_child(&config, child_identity, &ash_core::Input::user("child"))
            .await
            .unwrap();
        child.close().await.unwrap();
        let restored = runtime.restore_children(&[child_identity]).await.unwrap();
        restored[0].close().await.unwrap();
        root.close().await.unwrap();
        let resumed = runtime.resume(root.id()).await.unwrap().unwrap();
        resumed.close().await.unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 5);
        assert!(calls
            .iter()
            .all(|thread| *thread != std::thread::current().id()));
    }
}
