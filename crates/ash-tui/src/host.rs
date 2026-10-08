use std::{fmt, sync::Arc};

use ash_agent::Session;
use ash_collab::AgentControl;
use ash_core::{
    AshError, Conversation, Input, SessionEvent, SessionHistory, SessionId, SessionSummary,
    SessionView, TurnId,
};
use futures::{future::BoxFuture, stream::FuturesUnordered, StreamExt};

#[derive(Clone)]
pub(crate) struct ViewSource(Arc<dyn Fn() -> SessionView + Send + Sync>);

impl ViewSource {
    pub(crate) fn new(query: impl Fn() -> SessionView + Send + Sync + 'static) -> Self {
        Self(Arc::new(query))
    }

    pub(crate) fn read(&self) -> SessionView {
        (self.0)()
    }
}

impl fmt::Debug for ViewSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ViewSource")
    }
}

#[derive(Debug)]
pub(crate) enum Action {
    ListModels,
    SelectModel(String),
    Cancel,
    Undo,
    Compact,
    NewSession,
    ListSessions,
    ResumeSession(SessionId),
    ForkSession(TurnId),
}

impl Action {
    fn changes_session(&self) -> bool {
        matches!(
            self,
            Self::NewSession | Self::ResumeSession(_) | Self::Undo | Self::ForkSession(_)
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) enum UiEvent {
    ModelsListed {
        models: Vec<crate::ModelOption>,
    },
    ModelChanged {
        model: String,
        provider: String,
        protocol: String,
        warning: Option<String>,
    },
    CompactionCompleted {
        changed: bool,
        conversation: Conversation,
    },
    SessionsListed {
        sessions: Vec<SessionSummary>,
    },
    CommandFailed(String),
    Warning(String),
}

/// Model configuration remains owned by the embedding application.
pub trait ModelCatalog: Send + Sync {
    fn choices(&self, current: &str) -> Vec<crate::ModelOption>;
    fn resolve(&self, id: &str) -> anyhow::Result<ModelSelection>;
    fn remember(&self, id: String) -> BoxFuture<'static, anyhow::Result<()>>;
}

pub struct ModelSelection {
    pub name: String,
    pub provider: String,
    pub protocol: String,
    pub context_window: usize,
}

pub type InputRecorder =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), AshError>> + Send + Sync>;

pub(crate) enum ActionResult {
    None,
    Event(UiEvent),
    Closed {
        session_id: SessionId,
        result: anyhow::Result<()>,
    },
    Recovered {
        session_id: SessionId,
        history: Result<SessionHistory, AshError>,
    },
    Rejected {
        session: Session,
        error: anyhow::Error,
    },
    Changed {
        session: Session,
        events: tokio_stream::wrappers::BroadcastStream<SessionEvent>,
        history: Box<SessionHistory>,
        input: Option<Input>,
        model: ModelSelection,
    },
}

pub(crate) type Operation = BoxFuture<'static, anyhow::Result<ActionResult>>;

pub(crate) async fn close_session(session: &Session, control: &AgentControl) -> anyhow::Result<()> {
    let closed = session.close().await;
    let children = control.close(session.id()).await;
    match closed {
        Ok(()) | Err(AshError::Session(ash_core::SessionError::Closed)) => {}
        Err(error) => return Err(error.into()),
    }
    children?;
    Ok(())
}

pub(crate) fn view_source(control: &AgentControl, session: &Session) -> ViewSource {
    let control = control.clone();
    let session = session.clone();
    ViewSource::new(move || control.view(&session))
}

async fn switch_session(
    next: Session,
    input: Option<Input>,
    models: Arc<dyn ModelCatalog>,
) -> anyhow::Result<ActionResult> {
    let events = next.events();
    let prepared = async {
        let history = next.history().await?;
        let model = models.resolve(next.configuration().await?.model.as_str())?;
        Ok::<_, anyhow::Error>((history, model))
    }
    .await;
    match prepared {
        Ok((history, model)) => Ok(ActionResult::Changed {
            session: next,
            events,
            history: Box::new(history),
            input,
            model,
        }),
        Err(error) => Ok(ActionResult::Rejected {
            session: next,
            error,
        }),
    }
}

pub(crate) async fn run_action(
    action: Action,
    session: Session,
    control: AgentControl,
    models: Arc<dyn ModelCatalog>,
) -> anyhow::Result<ActionResult> {
    let event =
        match action {
            Action::Cancel => {
                session.cancel_current().await?;
                return Ok(ActionResult::None);
            }
            Action::ListModels => UiEvent::ModelsListed {
                models: models.choices(session.configuration().await?.model.as_str()),
            },
            Action::SelectModel(id) => {
                let selected = models.resolve(&id)?;
                session
                    .set_model(ash_core::ModelId::new(id.clone()), selected.context_window)
                    .await?;
                let warning =
                    models.remember(id).await.err().map(|error| {
                        format!("Model switched, but cannot save recent models: {error}")
                    });
                UiEvent::ModelChanged {
                    model: selected.name,
                    provider: selected.provider,
                    protocol: selected.protocol,
                    warning,
                }
            }
            Action::ListSessions => UiEvent::SessionsListed {
                sessions: control.runtime().list_sessions(Some(session.id())).await?,
            },
            Action::Compact => {
                let changed = session.compact(ash_core::CancellationToken::new()).await?;
                UiEvent::CompactionCompleted {
                    changed,
                    conversation: session.history().await?.conversation,
                }
            }
            Action::NewSession => {
                let next = control
                    .runtime()
                    .start_async(&session.configuration().await?)
                    .await?;
                return switch_session(next, None, models).await;
            }
            Action::ResumeSession(id) => {
                let next =
                    control.runtime().resume(id).await?.ok_or_else(|| {
                        anyhow::anyhow!("That saved chat is no longer available.")
                    })?;
                return switch_session(next, None, models).await;
            }
            Action::Undo | Action::ForkSession(_) => {
                let fork = match action {
                    Action::ForkSession(id) => session.fork_at(id).await?,
                    _ => session.undo().await?,
                }
                .ok_or_else(|| anyhow::anyhow!("No submitted turn is available to fork from."))?;
                return switch_session(fork.session, Some(fork.input), models).await;
            }
        };
    Ok(ActionResult::Event(event))
}

/// Owns session selection and every session tree that the TUI must close.
pub(crate) struct SessionHost {
    session: Session,
    control: AgentControl,
    models: Arc<dyn ModelCatalog>,
    tasks: FuturesUnordered<Operation>,
    retired: Vec<Session>,
}

impl SessionHost {
    pub(crate) fn new(
        session: Session,
        control: AgentControl,
        models: Arc<dyn ModelCatalog>,
    ) -> Self {
        Self {
            session,
            control,
            models,
            tasks: FuturesUnordered::new(),
            retired: Vec::new(),
        }
    }

    pub(crate) fn session(&self) -> &Session {
        &self.session
    }

    pub(crate) fn view_source(&self) -> ViewSource {
        view_source(&self.control, &self.session)
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(crate) fn start(&mut self, action: Action, operations: &mut FuturesUnordered<Operation>) {
        let tasks = if action.changes_session() {
            &mut self.tasks
        } else {
            operations
        };
        tasks.push(Box::pin(run_action(
            action,
            self.session.clone(),
            self.control.clone(),
            Arc::clone(&self.models),
        )));
    }

    pub(crate) async fn next(
        &mut self,
        operations: &mut FuturesUnordered<Operation>,
    ) -> Option<anyhow::Result<ActionResult>> {
        tokio::select! {
            result = self.tasks.next(), if !self.tasks.is_empty() => result,
            result = operations.next(), if !operations.is_empty() => result,
            else => None,
        }
    }

    /// Adoption is synchronous; failure to retire the old tree cannot undo it.
    pub(crate) fn adopt(&mut self, next: Session) {
        let previous = std::mem::replace(&mut self.session, next);
        self.retire(previous);
    }

    pub(crate) fn retire(&mut self, previous: Session) {
        self.retired.push(previous.clone());
        let control = self.control.clone();
        self.tasks.push(Box::pin(async move {
            let result = close_session(&previous, &control).await;
            Ok(ActionResult::Closed {
                session_id: previous.id(),
                result,
            })
        }));
    }

    pub(crate) fn finish_close(
        &mut self,
        id: SessionId,
        result: anyhow::Result<()>,
    ) -> Option<String> {
        match result {
            Ok(()) => {
                self.retired.retain(|session| session.id() != id);
                None
            }
            Err(error) => {
                tracing::warn!(session_id = %id, %error, "session cleanup failed");
                Some(format!("Cannot close chat {id}: {error}"))
            }
        }
    }

    pub(crate) async fn finish(&mut self, result: anyhow::Result<()>) -> anyhow::Result<()> {
        match (result, self.shutdown().await) {
            (Err(error), Err(cleanup)) => {
                Err(error.context(format!("session cleanup failed: {cleanup}")))
            }
            (result, Ok(())) => result,
            (Ok(()), cleanup) => cleanup,
        }
    }

    pub(crate) async fn shutdown(&mut self) -> anyhow::Result<()> {
        let mut cleanup = close_session(&self.session, &self.control).await;
        // Initialization must finish even when the terminal fails before adoption.
        while let Some(result) = self.tasks.next().await {
            let closed = match result {
                Ok(
                    ActionResult::Changed { session, .. } | ActionResult::Rejected { session, .. },
                ) => close_session(&session, &self.control).await,
                Ok(ActionResult::Closed { session_id, result }) => {
                    self.finish_close(session_id, result);
                    Ok(())
                }
                Err(error) => Err(error),
                Ok(_) => Ok(()),
            };
            if let Err(error) = closed {
                cleanup = cleanup.and(Err(error));
            }
        }
        for session in std::mem::take(&mut self.retired) {
            if let Err(error) = close_session(&session, &self.control).await {
                self.retired.push(session);
                cleanup = cleanup.and(Err(error));
            }
        }
        cleanup
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    struct TestModels;

    impl ash_core::ModelClient for TestModels {
        fn stream(
            &self,
            _: ash_core::ModelRequest,
        ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
            Ok(Box::pin(futures::stream::iter([
                Ok(ash_core::ModelEvent::Text("done".into())),
                Ok(ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn)),
            ])))
        }
    }

    impl ModelCatalog for TestModels {
        fn choices(&self, _: &str) -> Vec<crate::ModelOption> {
            Vec::new()
        }
        fn resolve(&self, id: &str) -> anyhow::Result<ModelSelection> {
            Ok(ModelSelection {
                name: id.into(),
                provider: "test".into(),
                protocol: "test".into(),
                context_window: 8192,
            })
        }
        fn remember(&self, _: String) -> BoxFuture<'static, anyhow::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    async fn live_session() -> (tempfile::TempDir, AgentControl, Session) {
        let directory = tempfile::TempDir::new().unwrap();
        let config = ash_agent::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime =
            ash_agent::Runtime::new(Arc::new(TestModels), directory.path(), |config, _| {
                ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config)
            });
        let control = AgentControl::new(runtime, vec![config.clone()]).unwrap();
        let session = control.runtime().start_async(&config).await.unwrap();
        (directory, control, session)
    }

    struct MissingModels;

    impl ModelCatalog for MissingModels {
        fn choices(&self, current: &str) -> Vec<crate::ModelOption> {
            TestModels.choices(current)
        }
        fn resolve(&self, _: &str) -> anyhow::Result<ModelSelection> {
            anyhow::bail!("model unavailable")
        }
        fn remember(&self, id: String) -> BoxFuture<'static, anyhow::Result<()>> {
            TestModels.remember(id)
        }
    }

    #[tokio::test]
    async fn preparation_failure_preserves_current_and_retires_only_the_candidate() {
        let (_directory, control, current) = live_session().await;
        let mut host = SessionHost::new(current.clone(), control.clone(), Arc::new(MissingModels));
        let candidate = control
            .runtime()
            .start_async(&current.configuration().await.unwrap())
            .await
            .unwrap();
        let result = switch_session(candidate.clone(), None, Arc::new(MissingModels))
            .await
            .unwrap();
        let ActionResult::Rejected { session, error } = result else {
            panic!("expected rejected selection")
        };
        assert_eq!(error.to_string(), "model unavailable");
        host.retire(session);
        assert_eq!(host.session().id(), current.id());
        assert!(current.history().await.is_ok());
        let mut operations = FuturesUnordered::new();
        let ActionResult::Closed { session_id, result } =
            host.next(&mut operations).await.unwrap().unwrap()
        else {
            panic!("expected cleanup")
        };
        assert!(host.finish_close(session_id, result).is_none());
        assert!(candidate.is_closed());
        assert!(!current.is_closed());
        host.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn retirement_failure_keeps_the_adopted_session_and_retries_at_exit() {
        let (_directory, control, previous) = live_session().await;
        let next = control
            .runtime()
            .start_async(&previous.configuration().await.unwrap())
            .await
            .unwrap();
        let mut host = SessionHost::new(previous.clone(), control, Arc::new(TestModels));
        host.adopt(next.clone());
        // Simulate root close succeeding before collaboration cleanup fails.
        previous.close().await.unwrap();
        assert!(host
            .finish_close(previous.id(), Err(anyhow::anyhow!("child cleanup failed")))
            .is_some());
        assert_eq!(host.session().id(), next.id());
        assert!(next.history().await.is_ok());
        host.shutdown().await.unwrap();
        assert!(previous.is_closed());
        assert!(next.is_closed());
        assert!(host.retired.is_empty());
    }

    #[tokio::test]
    async fn startup_or_render_failure_still_closes_current_and_unadopted_sessions() {
        let (_directory, control, current) = live_session().await;
        let mut host = SessionHost::new(current.clone(), control.clone(), Arc::new(TestModels));
        let prepared = run_action(
            Action::NewSession,
            current.clone(),
            control.clone(),
            Arc::new(TestModels),
        )
        .await
        .unwrap();
        let ActionResult::Changed { ref session, .. } = prepared else {
            panic!("expected prepared selection")
        };
        let candidate = session.clone();
        host.tasks.push(Box::pin(async move { Ok(prepared) }));
        let error = host
            .finish(Err(anyhow::anyhow!("initial render failed")))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "initial render failed");
        assert!(current.is_closed());
        assert!(candidate.is_closed());
        assert!(host.is_idle());
        // No unadopted actor or writer survives cleanup.
        assert!(control
            .runtime()
            .session(current.id())
            .is_none_or(|session| session.is_closed()));
    }

    #[tokio::test]
    async fn direct_new_session_inherits_the_selected_model_and_budget() {
        let (_directory, control, previous) = live_session().await;
        run_action(
            Action::SelectModel("other".into()),
            previous.clone(),
            control.clone(),
            Arc::new(TestModels),
        )
        .await
        .unwrap();
        let ActionResult::Changed {
            session, history, ..
        } = run_action(
            Action::NewSession,
            previous.clone(),
            control.clone(),
            Arc::new(TestModels),
        )
        .await
        .unwrap()
        else {
            panic!("expected new session")
        };
        assert!(!previous.is_closed());
        close_session(&previous, &control).await.unwrap();
        assert_ne!(previous.id(), session.id());
        assert!(history.conversation.turns().is_empty());
        let config = session.configuration().await.unwrap();
        assert_eq!(config.model.as_str(), "other");
        assert_eq!(config.max_context_tokens, 8192);
        session.close().await.unwrap();
        control.close(session.id()).await.unwrap();
    }

    #[tokio::test]
    async fn exit_settles_pending_resume_and_closes_its_children() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        };

        let directory = tempfile::TempDir::new().unwrap();
        let pause = Arc::new(AtomicBool::new(false));
        let started = Arc::new(tokio::sync::Notify::new());
        let (release, receiver) = std::sync::mpsc::channel();
        let receiver = Mutex::new(receiver);
        let init_pause = Arc::clone(&pause);
        let init_started = Arc::clone(&started);
        let config = ash_agent::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime = ash_agent::Runtime::new(
            Arc::new(TestModels),
            directory.path(),
            move |config, identity| {
                if !identity.is_root() && init_pause.load(Ordering::SeqCst) {
                    init_started.notify_one();
                    receiver
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
                ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config)
            },
        );
        let control = AgentControl::new(runtime, vec![config.clone()]).unwrap();
        let saved = control.runtime().start_async(&config).await.unwrap();
        saved.submit("seed").await.unwrap().wait().await.unwrap();
        let child = control
            .create(
                ash_core::ToolContext {
                    identity: saved.identity(),
                    cancellation: Default::default(),
                    deadline: None,
                },
                ash_collab::AgentArgs {
                    profile: "default".into(),
                    prompt: None,
                },
            )
            .await
            .unwrap();
        close_session(&saved, &control).await.unwrap();
        let current = control.runtime().start_async(&config).await.unwrap();
        pause.store(true, Ordering::SeqCst);

        let mut host = SessionHost::new(current.clone(), control.clone(), Arc::new(TestModels));
        host.tasks.push(Box::pin(run_action(
            Action::ResumeSession(saved.id()),
            current.clone(),
            control.clone(),
            Arc::new(TestModels),
        )));
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::select! {
                result = host.tasks.next() => panic!("resume completed before release: {}", result.is_some()),
                () = started.notified() => {}
            }
        }).await.unwrap();

        // Match App::run's exit path while initialization is still in flight.
        let mut cleanup = Box::pin(host.shutdown());
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut cleanup)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), cleanup)
            .await
            .unwrap()
            .unwrap();

        assert!(current.is_closed());
        assert!(control
            .runtime()
            .session(saved.id())
            .is_none_or(|session| session.is_closed()));
        assert!(control
            .child_session(saved.identity(), child.info.id)
            .is_err());
        // Reopening the persisted tree also verifies that cleanup released its writers.
        pause.store(false, Ordering::SeqCst);
        let resumed = control.runtime().resume(saved.id()).await.unwrap().unwrap();
        assert!(!control
            .child_session(saved.identity(), child.info.id)
            .unwrap()
            .is_closed());
        close_session(&resumed, &control).await.unwrap();
    }

    #[tokio::test]
    async fn failed_resume_preserves_the_current_session() {
        let (_directory, control, current) = live_session().await;
        let result = run_action(
            Action::ResumeSession(SessionId::new()),
            current.clone(),
            control.clone(),
            Arc::new(TestModels),
        )
        .await;
        assert!(result.is_err());
        assert!(!current.is_closed());
        let turn = current
            .submit("still usable")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert!(matches!(
            turn.result,
            ash_core::TurnResult::Stopped(ash_core::StopReason::EndTurn)
        ));
        current.close().await.unwrap();
        control.close(current.id()).await.unwrap();
    }
}
