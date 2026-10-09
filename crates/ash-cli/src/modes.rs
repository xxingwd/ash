use std::{
    io::Write,
    path::{Path, PathBuf},
};

use crate::input_history::InputHistory;
use crate::models::{self, Models};
use anyhow::{Context, Result};
use ash_agent::{
    install_skills, Agent, AgentConfig, Profile, PromptContext, Runtime, Skill, BASE_INSTRUCTIONS,
};
use ash_core::{ModelId, SessionEvent, TurnId, TurnResult};
use ash_tui::{ModelCatalog, ModelSelection};
use futures::StreamExt;
use owo_colors::OwoColorize;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::AsyncBufReadExt;

use crate::{Cli, Command};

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
        tokio::io::BufReader::new(tokio::io::stdin())
            .read_line(&mut input)
            .await?;
        input
    };
    let session = setup.control.runtime().start_async(&setup.config).await?;
    let mut events = session.events();
    let result = async {
        let submission = session.submit(input).await?;
        let completion = async {
            let turn = submission.wait().await?;
            setup.control.drain(&session).await?;
            Ok::<_, anyhow::Error>(turn)
        };
        tokio::pin!(completion);
        let mut stdout = std::io::stdout();
        let mut printed = std::collections::HashMap::new();
        let completed = loop {
            tokio::select! {
                biased;
                event = events.next() => match event {
                    Some(Ok(event)) => print_event(event, &mut stdout, &mut printed)?,
                    Some(Err(error)) => tracing::warn!(%error, "session event receiver lagged"),
                    None => break completion.await?,
                },
                result = &mut completion => break result?,
            }
        };
        let history = session.history().await?;
        for turn in history.conversation.turns() {
            write_turn(turn, &mut stdout, printed.entry(turn.id).or_default())?;
            if let TurnResult::Failed(error) = &turn.result {
                anyhow::bail!("{error}");
            }
        }
        if let TurnResult::Failed(error) = &completed.result {
            anyhow::bail!("{error}");
        }
        let stats = history.snapshot.stats;
        eprintln!(
            "[usage: {} in / {} out tokens, {} tools, {} ms]",
            stats.usage.input_tokens,
            stats.usage.output_tokens,
            stats.completed_tool_calls,
            stats.usage.generation_ms
        );
        Ok(())
    }
    .await;
    let closed = match session.close().await {
        Ok(()) | Err(ash_core::AshError::Session(ash_core::SessionError::Closed)) => Ok(()),
        Err(error) => Err(error.into()),
    };
    let children_closed = setup.control.close(session.id()).await.map_err(Into::into);
    result.and(closed).and(children_closed)
}

#[derive(Default)]
struct PrintedTurn {
    steps: usize,
    finished: bool,
}

fn print_event(
    event: SessionEvent,
    output: &mut impl Write,
    printed: &mut std::collections::HashMap<TurnId, PrintedTurn>,
) -> std::io::Result<()> {
    match event {
        SessionEvent::StepCommitted {
            turn_id,
            step,
            index,
        } => {
            let cursor = printed.entry(turn_id).or_default();
            if !cursor.finished && index == cursor.steps {
                write_step(&step, output)?;
                cursor.steps += 1;
            }
        }
        SessionEvent::ToolStarted { name, .. } => {
            eprintln!("{}", format!("[tool: {name}]").cyan());
        }
        SessionEvent::ToolFinished {
            result: Err(error), ..
        } => {
            eprintln!("{}", format!("[error: {error}]").red());
        }
        SessionEvent::Finished { turn, .. } => {
            write_turn(&turn, output, printed.entry(turn.id).or_default())?;
        }
        SessionEvent::Discarded {
            error: Some(error), ..
        } => {
            eprintln!("{}", format!("[error: {error}]").red());
        }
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
    printed: &mut PrintedTurn,
) -> std::io::Result<()> {
    if printed.finished {
        return Ok(());
    }
    for step in turn.steps.iter().skip(printed.steps) {
        write_step(step, output)?;
        printed.steps += 1;
    }
    writeln!(output)?;
    output.flush()?;
    printed.finished = true;
    Ok(())
}

struct InteractiveModels {
    models: Arc<Models>,
    recent: Arc<std::sync::RwLock<Vec<String>>>,
}

impl ModelCatalog for InteractiveModels {
    fn choices(&self, current: &str) -> Vec<ash_tui::ModelOption> {
        self.models.choices(
            current,
            &self
                .recent
                .read()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    fn resolve(&self, id: &str) -> Result<ModelSelection> {
        self.models.prepare(id)?;
        Ok(ModelSelection {
            name: self.models.display_name(id)?,
            provider: self.models.provider_name(id)?,
            protocol: self.models.protocol(id)?,
            context_window: self.models.context_window(id)?,
        })
    }

    fn remember(&self, id: String) -> futures::future::BoxFuture<'static, Result<()>> {
        let recent = Arc::clone(&self.recent);
        Box::pin(async move {
            let mut values = recent
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            let result = models::remember(&mut values, &id).await;
            *recent.write().unwrap_or_else(|error| error.into_inner()) = values;
            result
        })
    }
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
    let model = config.model.as_str();
    let history = InputHistory::default();
    let app = ash_tui::App::new(protocol, models.display_name(model)?, working_dir)
        .with_provider(models.provider_name(model)?)
        .with_input_history(history.load().await?);
    let session = control.runtime().start_async(&config).await?;
    let models = Arc::new(InteractiveModels {
        models,
        recent: Arc::new(std::sync::RwLock::new(recent_models)),
    });
    app.run(
        session,
        control,
        models,
        Arc::new(move |input| {
            let history = history.clone();
            Box::pin(async move { history.append(&input).await })
        }),
    )
    .await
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

    #[test]
    fn builtin_profiles_select_tools_without_inheriting_management() {
        let directory = tempfile::tempdir().unwrap();
        let tools = ash_tools::tools(directory.path().to_path_buf()).unwrap();
        let base = Agent::new(ash_core::ModelId::new("model"), tools);
        for config in profile_configs(&base).unwrap() {
            let agent = base.clone().configure(&config).unwrap();
            let profile = agent.profile().unwrap();
            let names = agent.tools().map(|tool| tool.name()).collect::<Vec<_>>();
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
            let names = agent.tools().map(|tool| tool.name()).collect::<Vec<_>>();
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
        assert_eq!(base.tools().count(), 7);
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
                "read",
                "skill",
                "agent",
                "message",
                "agent_status",
                "remove",
                "wait",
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
        let mut printed = std::collections::HashMap::new();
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
            input: Input::user("question").into(),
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
        write_turn(&turn, &mut output, printed.entry(turn.id).or_default()).unwrap();
        assert_eq!(printed[&turn.id].steps, 2);
        assert!(printed[&turn.id].finished);
        let followup = TurnId::new();
        print_event(
            SessionEvent::StepCommitted {
                turn_id: followup,
                index: 0,
                step: Arc::new(Step {
                    items: vec![Item::Text("followup".into())],
                }),
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "final tail\nfollowup");
        assert_eq!(printed[&followup].steps, 1);
        assert!(!printed[&followup].finished);
    }
}
