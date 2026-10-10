use std::{fmt, sync::Arc};

use ash_agent::Session;
use ash_app::{App, Project};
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

pub use ash_app::{ModelCatalog, ModelSelection};

pub type InputRecorder =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), AshError>> + Send + Sync>;

pub(crate) enum ActionResult {
    None,
    Event(UiEvent),
    Recovered {
        session_id: SessionId,
        history: Result<SessionHistory, AshError>,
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

pub(crate) fn view_source(app: &Arc<App>, session: &Session) -> ViewSource {
    let app = app.clone();
    let session = session.clone();
    ViewSource::new(move || app.view(&session))
}

async fn switch_session(
    next: Session,
    input: Option<Input>,
    models: Arc<dyn ModelCatalog>,
) -> anyhow::Result<ActionResult> {
    let observed = next.observe().await?;
    let model = models.resolve(next.configuration().await?.model.as_str())?;
    Ok(ActionResult::Changed {
        session: next,
        events: observed.events,
        history: Box::new(observed.history),
        input,
        model,
    })
}

pub(crate) async fn run_action(
    action: Action,
    session: Session,
    app: Arc<App>,
    project: Project,
) -> anyhow::Result<ActionResult> {
    let models = app.catalog();
    let event = match action {
        Action::Cancel => {
            session.cancel_current().await?;
            return Ok(ActionResult::None);
        }
        Action::ListModels => UiEvent::ModelsListed {
            models: models
                .choices(session.configuration().await?.model.as_str())
                .into_iter()
                .map(crate::ModelOption::from)
                .collect(),
        },
        Action::SelectModel(id) => {
            let changed = app.select_model(&session, id).await?;
            let selected = changed.selected;
            let warning = changed.warning;
            UiEvent::ModelChanged {
                model: selected.name,
                provider: selected.provider,
                protocol: selected.protocol,
                warning,
            }
        }
        Action::ListSessions => UiEvent::SessionsListed {
            sessions: app.list_sessions(&project, Some(session.id())).await?,
        },
        Action::Compact => {
            let changed = session.compact(ash_core::CancellationToken::new()).await?;
            UiEvent::CompactionCompleted {
                changed,
                conversation: session.history().await?.conversation,
            }
        }
        Action::NewSession => {
            let next = app.new_session(&project).await?;
            return switch_session(next, None, models).await;
        }
        Action::ResumeSession(id) => {
            let next = app
                .resume_session(&project, id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("That saved chat is no longer available."))?;
            return switch_session(next, None, models).await;
        }
        Action::Undo | Action::ForkSession(_) => {
            let fork = app
                .fork_session(
                    &session,
                    match action {
                        Action::ForkSession(id) => Some(id),
                        _ => None,
                    },
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("No submitted turn is available to fork from."))?;
            return switch_session(fork.session, Some(fork.input), models).await;
        }
    };
    Ok(ActionResult::Event(event))
}

/// Presentation selection. App retains execution sessions independently of this host.
pub(crate) struct SessionHost {
    session: Session,
    app: Arc<App>,
    project: Project,
    tasks: FuturesUnordered<Operation>,
}

impl SessionHost {
    pub(crate) fn new(session: Session, app: Arc<App>, project: Project) -> Self {
        Self {
            session,
            app,
            project,
            tasks: FuturesUnordered::new(),
        }
    }
    pub(crate) fn session(&self) -> &Session {
        &self.session
    }
    pub(crate) fn view_source(&self) -> ViewSource {
        view_source(&self.app, &self.session)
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
            self.app.clone(),
            self.project.clone(),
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
    pub(crate) fn adopt(&mut self, next: Session) {
        self.session = next;
    }
    pub(crate) async fn finish(&mut self, result: anyhow::Result<()>) -> anyhow::Result<()> {
        let cleanup = self.shutdown().await;
        match (result, cleanup) {
            (Err(error), Err(cleanup)) => {
                Err(error.context(format!("application shutdown failed: {cleanup}")))
            }
            (result, Ok(())) => result,
            (Ok(()), cleanup) => cleanup,
        }
    }
    pub(crate) async fn shutdown(&mut self) -> anyhow::Result<()> {
        while self.tasks.next().await.is_some() {}
        self.app.shutdown().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};

    struct Models {
        unavailable: bool,
    }
    impl ModelClient for Models {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            if request.context.current().unwrap().0.text() == "hold" {
                return Ok(Box::pin(futures::stream::pending()));
            }
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("done".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    impl ModelCatalog for Models {
        fn choices(&self, _: &str) -> Vec<ash_app::ModelOption> {
            Vec::new()
        }
        fn resolve(&self, id: &str) -> anyhow::Result<ModelSelection> {
            anyhow::ensure!(!self.unavailable, "model unavailable");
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
    async fn setup(unavailable: bool) -> (tempfile::TempDir, Arc<App>, Project, Session) {
        let directory = tempfile::tempdir().unwrap();
        let project = Project {
            directory: directory.path().canonicalize().unwrap(),
            name: None,
        };
        let config = ash_agent::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .with_profile(ash_agent::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let runtime = ash_agent::Runtime::new(
            Arc::new(Models { unavailable: false }),
            directory.path(),
            |config, _| ash_agent::Agent::new(config.model.clone(), Vec::new()).configure(config),
        );
        let control = ash_collab::AgentControl::new(runtime, vec![config.clone()]).unwrap();
        let app = Arc::new(App::with_runtime(
            project.clone(),
            control,
            config,
            Arc::new(Models { unavailable }),
        ));
        let session = app.new_session(&project).await.unwrap();
        (directory, app, project, session)
    }

    #[tokio::test]
    async fn switching_selection_keeps_the_previous_execution_alive_until_shutdown() {
        let (_directory, app, project, previous) = setup(false).await;
        previous.submit("hold").await.unwrap();
        previous.history().await.unwrap();
        let mut host = SessionHost::new(previous.clone(), app.clone(), project.clone());
        let ActionResult::Changed { session, .. } =
            run_action(Action::NewSession, previous.clone(), app.clone(), project)
                .await
                .unwrap()
        else {
            panic!("expected selection");
        };
        host.adopt(session.clone());
        assert_eq!(host.session().id(), session.id());
        assert!(!previous.is_closed());
        assert!(previous.snapshot().phase.is_active());
        host.shutdown().await.unwrap();
        assert!(previous.is_closed() && session.is_closed());
    }

    #[tokio::test]
    async fn preparation_failure_preserves_selection_and_shutdown_closes_unadopted_roots() {
        let (_directory, app, project, current) = setup(true).await;
        let mut host = SessionHost::new(current.clone(), app.clone(), project);
        let mut operations = FuturesUnordered::new();
        host.start(Action::NewSession, &mut operations);
        let error = match host.next(&mut operations).await.unwrap() {
            Err(error) => error,
            Ok(_) => panic!("expected failure"),
        };
        assert_eq!(error.to_string(), "model unavailable");
        assert_eq!(host.session().id(), current.id());
        assert!(!current.is_closed());
        host.shutdown().await.unwrap();
        assert!(current.is_closed());
        assert!(app.new_session(&host.project).await.is_err());
    }

    #[tokio::test]
    async fn initial_render_failure_still_finishes_pending_selection_and_closes_the_app() {
        let (_directory, app, project, current) = setup(false).await;
        let mut host = SessionHost::new(current.clone(), app.clone(), project);
        host.start(Action::NewSession, &mut FuturesUnordered::new());
        let error = host
            .finish(Err(anyhow::anyhow!("render failed")))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "render failed");
        assert!(current.is_closed());
        assert!(host.is_idle());
    }

    #[tokio::test]
    async fn failed_resume_leaves_the_current_session_usable() {
        let (_directory, app, project, current) = setup(false).await;
        assert!(run_action(
            Action::ResumeSession(SessionId::new()),
            current.clone(),
            app.clone(),
            project
        )
        .await
        .is_err());
        assert!(!current.is_closed());
        current
            .submit("still usable")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        app.shutdown().await.unwrap();
    }
}
