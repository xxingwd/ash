use std::{
    io::Write,
    path::{Path, PathBuf},
};

use crate::input_history::InputHistory;
use crate::models::{self, Models};
use anyhow::{Context, Result};
use ash_agent::{
    install_skills, Agent, AgentConfig, Profile, PromptContext, Runtime, Session, Skill,
    BASE_INSTRUCTIONS,
};
use ash_core::{Conversation, Input, ModelId, SessionEvent, SessionId, TurnId, TurnResult};
use ash_tui::{UiCommand, UiEvent, ViewSource};
use futures::StreamExt;
use owo_colors::OwoColorize;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::AsyncBufReadExt;

use crate::{Cli, Command};

struct InteractiveController {
    control: ash_collab::AgentControl,
    session: Session,
    event_tx: tokio::sync::mpsc::Sender<UiEvent>,
    command_rx: tokio::sync::mpsc::Receiver<UiCommand>,
    history_store: InputHistory,
    models: Arc<Models>,
    recent_models: Vec<String>,
}

struct SessionChange {
    session: Session,
    conversation: Conversation,
    input: Option<Input>,
}

struct Setup {
    models: Arc<Models>,
    recent_models: Vec<String>,
    control: ash_collab::AgentControl,
    config: AgentConfig,
    protocol: String,
    working_dir: PathBuf,
}

pub async fn run(mut cli: Cli) -> Result<()> {
    let command = cli.command.take();
    let mut setup = tokio::task::spawn_blocking(move || build_setup(&cli)).await??;
    if let Err(error) =
        models::remember(&mut setup.recent_models, setup.config.model.as_str()).await
    {
        tracing::warn!(%error, "cannot save recent models");
    }
    match command {
        Some(Command::Run { prompt, .. }) => run_print(setup, prompt).await,
        None => run_interactive(setup).await,
    }
}

fn build_setup(cli: &Cli) -> Result<Setup> {
    let (models, model, recent_models) = Models::load(cli)?;
    let max_context_tokens = models.context_window(&model)?;
    let working_dir = canonical_working_dir(std::env::current_dir()?)?;
    let skills = Skill::discover(&working_dir)?;
    let active_skill = resolve_active_skill(cli, &skills)?;
    let profile = Profile::builtin(&cli.profile)?;
    let tools = ash_tools::tools(working_dir.clone())?;

    let mut base = Agent::new(ModelId::new(model), tools)
        .with_system_prompt(BASE_INSTRUCTIONS)
        .with_prompt_context(PromptContext::load(&working_dir)?)
        .with_max_context_tokens(max_context_tokens);
    if let Some(skill) = &active_skill {
        base = skill.apply_overrides(base);
    }
    models.prepare(base.model().as_str())?;
    let protocol = models.protocol(base.model().as_str())?;
    let context_window = models.context_window(base.model().as_str())?;
    base = base.with_max_context_tokens(context_window);
    let definitions = profile_configs(&base)?;
    let config = definitions
        .iter()
        .find(|config| config.profile.as_ref() == Some(&profile))
        .cloned()
        .context("selected profile is missing from the built-in catalog")?;
    let initializer_models = models.clone();
    let session_directory = workspace_session_directory(&ash_core::ash_data_dir(), &working_dir)?;
    let runtime = Runtime::new(models.clone(), session_directory, move |config, _| {
        let agent = base.clone().configure(config)?;
        initializer_models
            .prepare(agent.model().as_str())
            .map_err(|error| ash_core::AshError::Config(error.to_string()))?;
        let limit = initializer_models
            .context_window(agent.model().as_str())
            .map_err(|error| ash_core::AshError::Config(error.to_string()))?;
        Ok(install_skills(
            agent.with_max_context_tokens(limit),
            skills.clone(),
            active_skill.as_ref(),
        )?)
    });
    let control = ash_collab::AgentControl::new(runtime, definitions)?;

    Ok(Setup {
        models,
        recent_models,
        control,
        config,
        protocol,
        working_dir,
    })
}

/// Resolve a working directory to its canonical, symlink-free absolute path so
/// that every consumer (skills, tools, prompts, session storage) agrees on one
/// identity for the same physical directory.
fn canonical_working_dir(working_dir: PathBuf) -> Result<PathBuf> {
    working_dir.canonicalize().with_context(|| {
        format!(
            "cannot resolve working directory: {}",
            working_dir.display()
        )
    })
}

fn workspace_session_directory(data_dir: &Path, working_dir: &Path) -> Result<PathBuf> {
    let canonical = canonical_working_dir(working_dir.to_path_buf())?;
    let key = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    Ok(data_dir.join("sessions").join(format!("{key:x}")))
}

fn profile_configs(base: &Agent) -> Result<Vec<AgentConfig>> {
    Profile::builtins()?
        .into_iter()
        .map(|profile| Ok(base.clone().with_profile(profile)?.config()))
        .collect()
}

fn resolve_active_skill(cli: &Cli, skills: &[Skill]) -> Result<Option<Skill>> {
    cli.skill
        .as_ref()
        .map(|skill_name| {
            skills
                .iter()
                .find(|skill| skill.name == *skill_name)
                .cloned()
                .with_context(|| format!("skill not found: {skill_name}"))
        })
        .transpose()
}

async fn run_print(setup: Setup, prompt: Option<String>) -> Result<()> {
    let input = if let Some(prompt) = prompt {
        prompt
    } else {
        let mut input = String::new();
        let mut stdin = tokio::io::BufReader::new(tokio::io::stdin());
        stdin.read_line(&mut input).await?;
        input
    };
    let session = setup.control.runtime().start(&setup.config)?;
    let mut events = session.events();
    let mut completion = Box::pin(session.submit(input).await?.wait());
    let mut stdout = std::io::stdout();
    let mut printed_steps = 0;

    let completed = loop {
        tokio::select! {
            biased;
            event = events.next() => match event {
                Some(Ok(event)) => print_event(event, &mut stdout, &mut printed_steps)?,
                Some(Err(error)) => tracing::warn!(%error, "session event receiver lagged"),
                None => break completion.await?,
            },
            result = &mut completion => {
                break result?;
            }
        }
    };
    write_turn(&completed, &mut stdout, &mut printed_steps)?;
    println!();
    print_usage(&completed);
    finish_print(&setup.control, session.identity()).await
}

async fn finish_print(
    control: &ash_collab::AgentControl,
    identity: ash_core::SessionIdentity,
) -> Result<()> {
    let pending = control.pending(identity).await;
    control.close(identity.id()).await?;
    if let Some(notice) = ash_collab::pending_notice(&pending?) {
        anyhow::bail!("Root turn ended before collaboration was collected.\nSnapshot at turn completion:\n{notice}\nAny running descendants were cancelled during shutdown.");
    }
    Ok(())
}

/// Print the completed turn's token usage to stderr, mirroring the tool
/// diagnostics already shown there. Useful when diagnosing a run.
fn print_usage(turn: &ash_core::Turn) {
    let stats = turn.stats;
    eprintln!(
        "[usage: {} in / {} out tokens, {} tools, {} ms]",
        stats.input_tokens,
        stats.output_tokens,
        turn.completed_tool_calls(),
        stats.generation_ms,
    );
}

fn print_event(
    event: SessionEvent,
    output: &mut impl Write,
    printed_steps: &mut usize,
) -> std::io::Result<()> {
    match event {
        SessionEvent::StepCommitted { step, index, .. } if index == *printed_steps => {
            write_step(&step, output)?;
            *printed_steps += 1;
        }
        SessionEvent::ToolStarted {
            name, arguments, ..
        } => {
            let target = if name == "receive" {
                arguments
                    .get("agent")
                    .and_then(|value| value.as_str())
                    .map(|name| format!(" waiting for agent={name}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            eprintln!("{}", format!("[tool: {name}]{target}").cyan());
        }
        SessionEvent::ToolFinished {
            result: Err(error), ..
        } => eprintln!("{}", format!("[error: {error}]").red()),
        SessionEvent::Finished { turn, .. } => {
            write_turn(&turn, output, printed_steps)?;
            match &turn.result {
                TurnResult::Failed(error) => {
                    eprintln!("{}", format!("[error: {error}]").red());
                }
                TurnResult::Stopped(_) | TurnResult::Cancelled | TurnResult::Truncated => {}
            }
        }
        SessionEvent::Discarded {
            error: Some(error), ..
        } => eprintln!("{}", format!("[error: {error}]").red()),
        _ => {}
    }
    Ok(())
}

fn write_step(step: &ash_core::Step, output: &mut impl Write) -> std::io::Result<()> {
    for text in step.items.iter().filter_map(ash_core::Item::text) {
        output.write_all(text.as_bytes())?;
    }
    output.flush()
}

fn write_turn(
    turn: &ash_core::Turn,
    output: &mut impl Write,
    printed_steps: &mut usize,
) -> std::io::Result<()> {
    for step in turn.steps.iter().skip(*printed_steps) {
        write_step(step, output)?;
        *printed_steps += 1;
    }
    Ok(())
}

async fn run_interactive(setup: Setup) -> Result<()> {
    let Setup {
        models,
        recent_models,
        control,
        config,
        protocol,
        working_dir,
    } = setup;
    let model = config.model.as_str().to_string();
    let (command_tx, command_rx) = tokio::sync::mpsc::channel::<UiCommand>(16);
    let (event_tx, event_rx) = tokio::sync::mpsc::channel(64);
    let event_rx = tokio_stream::wrappers::ReceiverStream::new(event_rx);
    let history_store = InputHistory::default();
    let input_history = history_store.load().await?;
    let app = ash_tui::App::new(protocol, models.display_name(&model)?, working_dir)
        .with_provider(models.provider_name(&model)?)
        .with_input_history(input_history);
    let session = control.runtime().start(&config)?;
    let app_handle = tokio::spawn(async move { app.run(event_rx, command_tx).await });

    InteractiveController {
        control,
        session,
        event_tx,
        command_rx,
        history_store,
        models,
        recent_models,
    }
    .run()
    .await;

    app_handle.await??;
    Ok(())
}

impl InteractiveController {
    async fn run(mut self) {
        let _ = self
            .event_tx
            .send(UiEvent::ConversationChanged {
                source: self.view_source(),
                conversation: Conversation::new(),
                input: None,
            })
            .await;
        let mut events = self.session.events();
        loop {
            tokio::select! {
                event = events.next() => match event {
                    Some(Ok(event)) => {
                        let finished = matches!(&event, SessionEvent::Finished { .. });
                        self.send_ui_event(UiEvent::Session { session_id: self.session.id(), event }).await;
                        if finished {
                            match self.control.pending(self.session.identity()).await {
                                Ok(pending) => {
                                    if let Some(notice) = ash_collab::pending_notice(&pending) {
                                        self.send_ui_event(UiEvent::Warning(notice)).await;
                                    }
                                }
                                Err(error) => self.send_ui_event(UiEvent::Warning(format!("Cannot inspect collaboration: {error}"))).await,
                            }
                        }
                    }
                    Some(Err(error)) => {
                        tracing::warn!(%error, "session event receiver lagged");
                        match self.session.history().await {
                            Ok(history) => self.send_ui_event(UiEvent::SessionRecovered(history)).await,
                            Err(error) => self.send_ui_event(UiEvent::Warning(format!("Cannot refresh conversation: {error}"))).await,
                        }
                    }
                    None => break,
                },
                command = self.command_rx.recv() => {
                    let Some(command) = command else { break };
                    let change = match command {
                        UiCommand::Submit { input, reply } => {
                            let result = match self.session.try_submit(input.clone()) {
                                Ok(turn) => {
                                    let turn_id = turn.id();
                                    self.record_input(&input).await;
                                    Ok(turn_id)
                                }
                                Err(error) => Err(error.into()),
                            };
                            let _ = reply.send(result);
                            None
                        }
                        UiCommand::Cancel => {
                            if let Err(error) = self.session.cancel().await {
                                self.send_ui_event(UiEvent::CommandFailed(error.to_string())).await;
                            }
                            None
                        }
                        UiCommand::Undo => Some(self.fork_session(None).await),
                        UiCommand::Compact => { self.compact_session().await; None }
                        UiCommand::NewSession => Some(self.new_session().await),
                        UiCommand::ListModels => {
                            match self.session.configuration().await {
                                Ok(config) => self.send_ui_event(UiEvent::ModelsListed { models: self.models.choices(config.model.as_str(), &self.recent_models) }).await,
                                Err(error) => self.send_ui_event(UiEvent::CommandFailed(error.to_string())).await,
                            }
                            None
                        }
                        UiCommand::SelectModel(id) => { self.select_model(id).await; None }
                        UiCommand::ListSessions => { self.list_sessions().await; None }
                        UiCommand::ResumeSession(id) => Some(self.resume_session(id).await),
                        UiCommand::ForkSession(id) => Some(self.fork_session(Some(id)).await),
                        UiCommand::Exit => {
                            let _ = self.session.cancel().await;
                            if let Err(error) = self.control.close(self.session.id()).await {
                                tracing::warn!(%error, "cannot close collaboration");
                            }
                            break;
                        }
                    };
                    if let Some(change) = change {
                        match change {
                            Ok(change) => {
                                self.adopt_session(change).await;
                                events = self.session.events();
                            }
                            Err(error) => self.send_ui_event(UiEvent::CommandFailed(error)).await,
                        }
                    }
                }
            }
        }
    }

    async fn select_model(&mut self, id: String) {
        let result = async {
            self.models.prepare(&id)?;
            let context_window = self.models.context_window(&id)?;
            let protocol = self.models.protocol(&id)?;
            let model = self.models.display_name(&id)?;
            let provider = self.models.provider_name(&id)?;
            self.session
                .set_model(ModelId::new(id.clone()), context_window)
                .await?;
            self.send_ui_event(UiEvent::ModelChanged {
                model,
                provider,
                protocol,
            })
            .await;
            if let Err(error) = models::remember(&mut self.recent_models, &id).await {
                self.send_ui_event(UiEvent::Warning(format!(
                    "Model switched, but cannot save recent models: {error}"
                )))
                .await;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            self.send_ui_event(UiEvent::CommandFailed(format!(
                "Cannot switch model: {error:#}"
            )))
            .await;
        }
    }

    async fn record_input(&self, input: &str) {
        if let Err(error) = self.history_store.append(input).await {
            tracing::warn!(%error, "failed to persist input history");
        }
    }

    fn view_source(&self) -> ViewSource {
        let control = self.control.clone();
        let session = self.session.clone();
        ViewSource::new(move || control.view(&session))
    }

    async fn send_ui_event(&self, event: UiEvent) {
        let _ = self.event_tx.send(event).await;
    }

    async fn refresh_model(&mut self) -> Result<()> {
        let config = self.session.configuration().await?;
        let id = config.model.as_str();
        self.send_ui_event(UiEvent::ModelChanged {
            model: self.models.display_name(id)?,
            provider: self.models.provider_name(id)?,
            protocol: self.models.protocol(id)?,
        })
        .await;
        Ok(())
    }

    async fn new_session(&self) -> Result<SessionChange, String> {
        let config = self
            .session
            .configuration()
            .await
            .map_err(|error| error.to_string())?;
        let session = self
            .control
            .runtime()
            .start(&config)
            .map_err(|error| error.to_string())?;
        Ok(SessionChange {
            session,
            conversation: Conversation::new(),
            input: None,
        })
    }

    async fn adopt_session(&mut self, change: SessionChange) {
        if let Err(error) = self.control.close(self.session.id()).await {
            self.send_ui_event(UiEvent::Warning(format!(
                "Cannot close previous collaboration: {error}"
            )))
            .await;
        }
        self.session = change.session;
        if let Err(error) = self.refresh_model().await {
            self.send_ui_event(UiEvent::Warning(format!(
                "Cannot display session model: {error}"
            )))
            .await;
        }
        self.send_ui_event(UiEvent::ConversationChanged {
            source: self.view_source(),
            conversation: change.conversation,
            input: change.input,
        })
        .await;
    }

    async fn compact_session(&self) {
        let result = tokio::select! {
            biased;
            () = self.event_tx.closed() => return,
            result = self.session.compact(ash_core::CancellationToken::new()) => result,
        };
        let event = match result {
            Ok(changed) => match self.session.history().await {
                Ok(history) => UiEvent::CompactionCompleted {
                    changed,
                    conversation: history.conversation,
                },
                Err(error) => {
                    UiEvent::CommandFailed(format!("Failed to load compacted context: {error}"))
                }
            },
            Err(error) => UiEvent::CommandFailed(format!("Failed to compact context: {error}")),
        };
        self.send_ui_event(event).await;
    }

    async fn list_sessions(&self) {
        let event = match self
            .control
            .runtime()
            .list_sessions(Some(self.session.id()))
            .await
        {
            Ok(sessions) => UiEvent::SessionsListed { sessions },
            Err(error) => UiEvent::CommandFailed(format!("Failed to list saved chats: {error}")),
        };
        self.send_ui_event(event).await;
    }

    async fn resume_session(&self, session_id: SessionId) -> Result<SessionChange, String> {
        let session = self
            .control
            .runtime()
            .resume(session_id)
            .await
            .map_err(|error| format!("Failed to resume saved chat: {error}"))?
            .ok_or_else(|| "That saved chat is no longer available.".to_string())?;
        let conversation = session
            .history()
            .await
            .map_err(|error| format!("Failed to restore chat: {error}"))?
            .conversation;
        self.control
            .restore(session.identity())
            .await
            .map_err(|error| format!("Failed to restore collaboration: {error}"))?;
        Ok(SessionChange {
            session,
            conversation,
            input: None,
        })
    }

    async fn fork_session(&self, turn_id: Option<TurnId>) -> Result<SessionChange, String> {
        let (result, unavailable, failure, restore_failure) = match turn_id {
            Some(id) => (
                self.session.fork_at(id).await,
                "That prompt is no longer available to fork from.",
                "Failed to fork the current chat",
                "Failed to fork the current chat",
            ),
            None => (
                self.session.undo().await,
                "No submitted turn is available to undo.",
                "Failed to undo the last turn",
                "Failed to restore the undo result",
            ),
        };
        let forked = result
            .map_err(|error| format!("{failure}: {error}"))?
            .ok_or_else(|| unavailable.to_string())?;
        let conversation = forked
            .session
            .history()
            .await
            .map_err(|error| format!("{restore_failure}: {error}"))?
            .conversation;
        Ok(SessionChange {
            session: forked.session,
            conversation,
            input: Some(forked.input),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initialize(
        config: &ash_agent::AgentConfig,
        _: ash_core::SessionIdentity,
    ) -> Result<Agent, ash_core::AshError> {
        Agent::new(ModelId::new("test"), Vec::new()).configure(config)
    }

    #[cfg(unix)]
    #[test]
    fn canonical_working_dir_resolves_symlinks_and_dot_segments() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, root.path().join("link")).unwrap();

        let resolved = canonical_working_dir(root.path().join("link").join(".")).unwrap();

        assert_eq!(resolved, std::fs::canonicalize(&real).unwrap());
    }

    #[tokio::test]
    async fn sessions_are_scoped_to_canonical_working_directory() {
        struct Model;
        impl ash_core::ModelClient for Model {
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

        let data = tempfile::tempdir().unwrap();
        let first = data.path().join("first");
        let second = data.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let first_directory = workspace_session_directory(data.path(), &first).unwrap();
        assert_eq!(
            first_directory,
            workspace_session_directory(data.path(), &first.join(".")).unwrap()
        );
        let second_directory = workspace_session_directory(data.path(), &second).unwrap();
        assert_ne!(first_directory, second_directory);

        let model = Arc::new(Model);
        let agent = Agent::new(ModelId::new("test"), Vec::new());
        let first_runtime = Runtime::new(model.clone(), &first_directory, initialize);
        let session = first_runtime.start(&agent.config()).unwrap();
        let id = session.id();
        session
            .submit("first turn")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        session.close().await.unwrap();

        let restarted = Runtime::new(
            model.clone(),
            workspace_session_directory(data.path(), &first).unwrap(),
            initialize,
        );
        assert_eq!(restarted.list_sessions(None).await.unwrap().len(), 1);
        assert!(restarted.resume(id).await.unwrap().is_some());

        let other = Runtime::new(model, second_directory, initialize);
        assert!(other.list_sessions(None).await.unwrap().is_empty());
        assert!(other.resume(id).await.unwrap().is_none());
    }

    fn print_test_control(
        running: bool,
    ) -> (
        tempfile::TempDir,
        ash_collab::AgentControl,
        ash_core::SessionIdentity,
    ) {
        struct Model(bool);
        impl ash_core::ModelClient for Model {
            fn stream(
                &self,
                _: ash_core::ModelRequest,
            ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
                if self.0 {
                    Ok(Box::pin(futures::stream::pending()))
                } else {
                    Ok(Box::pin(futures::stream::iter([
                        Ok(ash_core::ModelEvent::Text("child finished".into())),
                        Ok(ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn)),
                    ])))
                }
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(
            std::sync::Arc::new(Model(running)),
            directory.path(),
            initialize,
        );
        let definition = Agent::new(ModelId::new("test"), Vec::new())
            .with_profile(Profile::builtin("default").unwrap())
            .unwrap();
        let control = ash_collab::AgentControl::new(runtime, vec![definition.config()]).unwrap();
        (
            directory,
            control,
            ash_core::SessionIdentity::root(SessionId::new()),
        )
    }

    #[tokio::test]
    async fn failed_session_selection_preserves_the_current_turn() {
        struct Pending;
        impl ash_core::ModelClient for Pending {
            fn stream(
                &self,
                _: ash_core::ModelRequest,
            ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
                Ok(Box::pin(futures::stream::pending()))
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(std::sync::Arc::new(Pending), directory.path(), initialize);
        let agent = Agent::new(ModelId::new("test"), Vec::new());
        let control = ash_collab::AgentControl::new(
            runtime.clone(),
            vec![agent
                .clone()
                .with_profile(Profile::builtin("default").unwrap())
                .unwrap()
                .config()],
        )
        .unwrap();
        let session = runtime.start(&agent.config()).unwrap();
        let id = session.id();
        let mut turn = session.submit("working").await.unwrap();
        turn.wait_started().await.unwrap();
        let (event_tx, mut events) = tokio::sync::mpsc::channel(8);
        let (_commands, command_rx) = tokio::sync::mpsc::channel(8);
        let controller = InteractiveController {
            control,
            session,
            event_tx,
            command_rx,
            history_store: InputHistory::default(),
            models: Arc::new(Models::default()),
            recent_models: Vec::new(),
        };
        assert!(controller.resume_session(SessionId::new()).await.is_err());
        assert!(controller.fork_session(Some(TurnId::new())).await.is_err());
        assert!(controller.fork_session(None).await.is_err());
        assert_eq!(controller.session.id(), id);
        assert!(events.try_recv().is_err());
        turn.cancellation_token().cancel();
        assert!(matches!(
            turn.wait().await,
            Err(ash_core::AshError::Cancelled)
        ));
    }

    #[tokio::test]
    async fn new_session_uses_the_current_sessions_configuration_without_copying_history() {
        struct Done;
        impl ash_core::ModelClient for Done {
            fn stream(
                &self,
                _: ash_core::ModelRequest,
            ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
                Ok(Box::pin(futures::stream::iter([Ok(
                    ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn),
                )])))
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let base = Agent::new(
            ModelId::new("test"),
            ash_tools::tools(directory.path().to_path_buf()).unwrap(),
        );
        let config = base
            .clone()
            .with_profile(Profile::builtin("review").unwrap())
            .unwrap()
            .config();
        let definitions = profile_configs(&base).unwrap();
        let runtime = Runtime::new(Arc::new(Done), directory.path(), move |config, _| {
            base.clone().configure(config)
        });
        let control = ash_collab::AgentControl::new(runtime, definitions).unwrap();
        let session = control.runtime().start(&config).unwrap();
        session
            .submit("original")
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        session
            .set_model(ModelId::new("other"), 1234)
            .await
            .unwrap();
        let expected = session.configuration().await.unwrap();
        let (event_tx, _events) = tokio::sync::mpsc::channel(1);
        let (_commands, command_rx) = tokio::sync::mpsc::channel(1);
        let controller = InteractiveController {
            control,
            session,
            event_tx,
            command_rx,
            history_store: InputHistory::default(),
            models: Arc::new(Models::default()),
            recent_models: Vec::new(),
        };
        let change = controller.new_session().await.unwrap();
        assert_ne!(change.session.id(), controller.session.id());
        assert_eq!(change.session.configuration().await.unwrap(), expected);
        assert!(change
            .session
            .history()
            .await
            .unwrap()
            .conversation
            .turns()
            .is_empty());
        assert_eq!(
            controller
                .session
                .history()
                .await
                .unwrap()
                .conversation
                .turns()
                .len(),
            1
        );
        change.session.close().await.unwrap();
        controller.session.close().await.unwrap();
    }

    #[tokio::test]
    async fn print_exit_requires_receipt_and_always_closes_running_descendants() {
        for state in ["running", "unread", "received"] {
            let (_directory, control, root) = print_test_control(state == "running");
            let context = ash_core::ToolContext {
                identity: root,
                cancellation: ash_core::CancellationToken::new(),
                deadline: None,
            };
            let created = control
                .create(
                    context.clone(),
                    ash_collab::AgentArgs {
                        profile: "default".into(),
                        prompt: Some("do work".into()),
                    },
                )
                .await
                .unwrap();
            let child = created.info.id;
            let args = ash_collab::WaitArgs { agent_id: child };
            if state != "running" {
                control.wait(context.clone(), args.clone()).await.unwrap();
            }
            if state == "received" {
                let parent = control
                    .runtime()
                    .initialize(&Agent::new(ModelId::new("test"), Vec::new()).config(), root)
                    .unwrap();
                let wait = parent
                    .tools()
                    .iter()
                    .find(|tool| tool.name() == "receive")
                    .unwrap();
                let args = serde_json::json!({"agent":created.info.agent});
                let output = wait.execute(context.clone(), args.clone()).await.unwrap();
                wait.committed(context, &args, &output).await.unwrap();
            }
            let result = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                finish_print(&control, root),
            )
            .await
            .unwrap();
            if state == "received" {
                assert!(result.is_ok());
            } else {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(&child.to_string()));
                assert!(error.contains(state));
                assert!(error.contains("before collaboration was collected"));
            }
            assert!(control
                .pending(root)
                .await
                .unwrap()
                .iter()
                .all(|work| work.state != ash_collab::PendingState::Running));
        }
    }

    #[tokio::test]
    async fn print_exit_without_delegation_does_not_require_wait() {
        let (_directory, control, root) = print_test_control(false);
        assert!(finish_print(&control, root).await.is_ok());
    }

    #[test]
    fn builtin_profiles_select_tools_without_inheriting_management() {
        let directory = tempfile::tempdir().unwrap();
        let tools = ash_tools::tools(directory.path().to_path_buf()).unwrap();
        let base = Agent::new(ash_core::ModelId::new("model"), tools);
        for config in profile_configs(&base).unwrap() {
            let agent = base.clone().configure(&config).unwrap();
            let profile = agent.profile().unwrap();
            let names = agent
                .tools()
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>();
            assert_eq!(names.contains(&"write"), profile.name() == "default");
            assert_eq!(names.contains(&"edit"), profile.name() == "default");
            assert!(names.contains(&"bash"));
            assert!(!names.contains(&"agent"));
            assert!(agent
                .system_prompt()
                .unwrap()
                .starts_with(profile.instructions()));
        }
    }

    #[test]
    fn startup_skill_adds_tools_to_profiles_without_removing_existing_tools() {
        let directory = tempfile::tempdir().unwrap();
        let skill_dir = directory.path().join(".agents/skills/ash-test-extension");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(skill_dir.join("SKILL.md"),
            "---\nname: ash-test-extension\ndescription: Test extension\ntools: [write, read]\n---\nextension rules").unwrap();
        let skill = Skill::discover(directory.path())
            .unwrap()
            .into_iter()
            .find(|skill| skill.name == "ash-test-extension")
            .unwrap();
        let base = Agent::new(
            ash_core::ModelId::new("model"),
            ash_tools::tools(directory.path().to_path_buf()).unwrap(),
        );
        for config in profile_configs(&base).unwrap() {
            let agent = install_skills(
                base.clone().configure(&config).unwrap(),
                vec![skill.clone()],
                Some(&skill),
            )
            .unwrap();
            let names = agent
                .tools()
                .iter()
                .map(|tool| tool.name())
                .collect::<Vec<_>>();
            assert!(names.contains(&"write"));
            assert!(names.contains(&"bash"));
            assert!(names.contains(&"skill"));
            assert_eq!(names.iter().filter(|name| **name == "read").count(), 1);
            let prompt = agent.system_prompt().unwrap();
            assert_eq!(prompt.matches("extension rules").count(), 1);
            assert!(!agent
                .without_tools(&["skill"])
                .system_prompt()
                .unwrap()
                .contains("extension rules"));
        }
        let mut invalid = skill.clone();
        invalid.tools = Some(vec!["unknown".into()]);
        assert!(install_skills(base.clone(), vec![], Some(&invalid)).is_err());
        assert_eq!(base.tools().len(), 7);
    }

    #[tokio::test]
    async fn resumed_explicit_profiles_rebuild_root_tools_without_restoring_skills() {
        struct InspectModel(std::sync::Mutex<Vec<ash_core::ModelRequest>>);
        impl ash_core::ModelClient for InspectModel {
            fn stream(
                &self,
                request: ash_core::ModelRequest,
            ) -> Result<ash_core::ModelStream, ash_core::ProtocolError> {
                self.0.lock().unwrap().push(request);
                Ok(Box::pin(futures::stream::iter([
                    Ok(ash_core::ModelEvent::Text("done".into())),
                    Ok(ash_core::ModelEvent::Stop(ash_core::StopReason::EndTurn)),
                ])))
            }
        }
        for profile in ["review", "explore"] {
            let directory = tempfile::tempdir().unwrap();
            let model = Arc::new(InspectModel(std::sync::Mutex::new(Vec::new())));
            let base = Agent::new(
                ModelId::new("test"),
                ash_tools::tools(directory.path().to_path_buf()).unwrap(),
            );
            let skill = Skill::from_markdown(&directory.path().join("SKILL.md"),
                "---\nname: extension\ndescription: Test extension\ntools: [write]\n---\nstartup skill rules").unwrap();
            let definitions = profile_configs(&base).unwrap();
            let config = definitions
                .iter()
                .find(|config| config.profile.as_ref().unwrap().name() == profile)
                .unwrap()
                .clone();
            let initial_base = base.clone();
            let initial_skill = skill.clone();
            let runtime = Runtime::new(model.clone(), directory.path(), move |config, _| {
                Ok(install_skills(
                    initial_base.clone().configure(config)?,
                    vec![initial_skill.clone()],
                    Some(&initial_skill),
                )?)
            });
            let control = ash_collab::AgentControl::new(runtime.clone(), definitions).unwrap();
            let runtime = control.runtime();
            let session = runtime.start(&config).unwrap();
            let id = session.id();
            session.submit("first").await.unwrap().wait().await.unwrap();
            session.close().await.unwrap();

            // A new process has discoverable skills, but no explicitly active startup skill.
            let definitions = profile_configs(&base).unwrap();
            let runtime = Runtime::new(model.clone(), directory.path(), move |config, _| {
                Ok(install_skills(
                    base.clone().configure(config)?,
                    vec![skill.clone()],
                    None,
                )?)
            });
            let control = ash_collab::AgentControl::new(runtime.clone(), definitions).unwrap();
            let runtime = control.runtime();
            let resumed = runtime.resume(id).await.unwrap().unwrap();
            control.restore(resumed.identity()).await.unwrap();
            resumed
                .submit("continue")
                .await
                .unwrap()
                .wait()
                .await
                .unwrap();
            let fresh = runtime.start(&config).unwrap();
            fresh.submit("fresh").await.unwrap().wait().await.unwrap();

            let requests = model.0.lock().unwrap();
            assert!(requests[0].tools.iter().any(|tool| tool.name == "write"));
            let names = |request: &ash_core::ModelRequest| {
                request
                    .tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(names(&requests[1]), names(&requests[2]));
            for name in [
                "read", "skill", "agent", "message", "receive", "list", "remove",
            ] {
                assert!(
                    requests[1].tools.iter().any(|tool| tool.name == name),
                    "missing {name}"
                );
            }
            assert!(!requests[1]
                .tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "write" | "edit")));
            assert!(!requests[1]
                .system
                .as_deref()
                .unwrap()
                .contains("startup skill rules"));
            assert!(requests[1]
                .system
                .as_deref()
                .unwrap()
                .contains(Profile::builtin(profile).unwrap().instructions()));
        }
    }

    #[test]
    fn print_output_ignores_retry_previews_and_recovers_missed_steps_once() {
        use ash_core::{Input, Item, Step, StopReason, Turn};
        use std::sync::Arc;
        let id = TurnId::new();
        let step = Arc::new(Step {
            items: vec![Item::Text("final".into())],
        });
        let mut output = Vec::new();
        let mut printed = 0;
        print_event(
            SessionEvent::Text {
                turn_id: id,
                text: "discarded".into(),
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        print_event(
            SessionEvent::Retrying { turn_id: id },
            &mut output,
            &mut printed,
        )
        .unwrap();
        assert!(output.is_empty());
        print_event(
            SessionEvent::StepCommitted {
                turn_id: id,
                index: 0,
                step: Arc::clone(&step),
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        let turn = Arc::new(Turn {
            id,
            input: Input::user("question"),
            steps: vec![
                step,
                Arc::new(Step {
                    items: vec![Item::Text(" tail".into())],
                }),
            ],
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: Default::default(),
        });
        print_event(
            SessionEvent::Finished {
                turn: Arc::clone(&turn),
                summary: None,
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        write_turn(&turn, &mut output, &mut printed).unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "final tail");
        assert_eq!(printed, 2);
    }
}
