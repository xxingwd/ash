use std::{path::PathBuf, sync::Arc};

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
}

impl Runtime {
    /// Use the embedding application's session directory and agent initializer.
    #[must_use]
    pub fn new(
        model: Arc<dyn ModelClient>,
        session_directory: impl Into<PathBuf>,
        initialize: impl Fn(&AgentConfig) -> Result<Agent, AshError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            model,
            initialize: Arc::new(move |config, _| initialize(config)),
            session_store: Arc::new(JsonlSessionStore::new(session_directory)),
        }
    }

    #[must_use]
    pub fn session_directory(&self) -> PathBuf {
        self.session_store.directory().to_path_buf()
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

    pub fn start(&self, config: &AgentConfig) -> Result<Session, AshError> {
        self.start_at(config, SessionIdentity::root(SessionId::new()))
    }

    pub fn start_child(
        &self,
        config: &AgentConfig,
        parent: SessionIdentity,
    ) -> Result<Session, AshError> {
        self.start_at(config, parent.child())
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
            self.initialize(config, identity)?,
            self.clone(),
            identity,
        );
        state.initialize(title).await?;
        Ok(Session::spawn(state))
    }

    pub async fn receipt_recorded(
        &self,
        session: SessionId,
        message_id: &str,
    ) -> Result<bool, ash_core::AshError> {
        self.session_store
            .receipt_recorded(session, message_id)
            .await
    }

    pub async fn restore_child(
        &self,
        identity: SessionIdentity,
    ) -> Result<Option<Session>, AshError> {
        let Some(opened) = self.session_store.open(identity.id()).await? else {
            return Ok(None);
        };
        if identity.is_root() || opened.session.identity != identity {
            return Err(AshError::Config("child identity mismatch".into()));
        }
        Ok(Some(Session::spawn(SessionActorState::restore(
            self.clone(),
            opened,
        )?)))
    }

    /// Read saved configuration before running the same initialization as `start`.
    pub async fn resume(&self, session_id: SessionId) -> Result<Option<Session>, AshError> {
        let Some(opened) = self.session_store.open(session_id).await? else {
            return Ok(None);
        };
        if !opened.session.identity.is_root() {
            return Err(SessionError::ChildSession.into());
        }
        Ok(Some(Session::spawn(SessionActorState::restore(
            self.clone(),
            opened,
        )?)))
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

    /// List every session in one collaboration tree, root included.
    ///
    /// # Errors
    ///
    /// Returns `AshError` when the session store cannot be read.
    pub async fn session_tree(
        &self,
        root_id: SessionId,
    ) -> Result<Vec<SessionSummary>, ash_core::AshError> {
        self.session_store.tree(root_id).await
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

    pub(crate) fn session_store_handle(&self) -> Arc<JsonlSessionStore> {
        Arc::clone(&self.session_store)
    }
}
