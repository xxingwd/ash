use crate::{config::AppConfig, models::Models};
use anyhow::{Context, Result};
use ash_agent::{
    install_skills, Agent, AgentConfig, Profile, PromptContext, Runtime, Skill, BASE_INSTRUCTIONS,
};
use ash_core::ModelId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub directory: PathBuf,
    pub name: Option<String>,
}

impl Project {
    pub(crate) fn canonicalize(mut self) -> Result<Self> {
        self.directory = canonical_working_dir(self.directory)?;
        anyhow::ensure!(
            std::fs::metadata(&self.directory)?.is_dir(),
            "project directory is not a directory"
        );
        Ok(self)
    }
}

pub(crate) struct Environment {
    pub control: ash_collab::AgentControl,
    pub config: AgentConfig,
}

#[cfg(test)]
fn build_environment(
    options: &AppConfig,
    models: Arc<Models>,
    model: &str,
    project: &Project,
) -> Result<Environment> {
    build_environment_with_tools(
        options,
        models,
        model,
        project,
        Vec::new(),
        &Default::default(),
    )
}

pub(crate) fn build_environment_with_tools(
    options: &AppConfig,
    models: Arc<Models>,
    model: &str,
    project: &Project,
    extra_tools: Vec<Arc<dyn ash_core::Tool>>,
    extensions: &crate::ExtensionConfiguration,
) -> Result<Environment> {
    let working_dir = canonical_working_dir(project.directory.clone())?;
    let skills = Skill::discover(&working_dir)?
        .into_iter()
        .filter(|skill| !extensions.disabled_skills.contains(&skill.name))
        .collect::<Vec<_>>();
    let active_skill = resolve_active_skill(options, &skills)?;
    let profile = Profile::builtin(&options.profile)?;
    let mut tools = ash_tools::tools(working_dir.clone())?;
    tools.extend(extra_tools);

    let mut base = Agent::new(ModelId::new(model), tools)
        .with_system_prompt(BASE_INSTRUCTIONS)
        .with_prompt_context(PromptContext::load(&working_dir)?);
    if let Some(skill) = &active_skill {
        base = skill.apply_overrides(base);
    }
    base = models.configure_agent(base)?;
    let definitions = profile_configs(&base)?;
    let config = definitions
        .iter()
        .find(|config| config.profile.as_ref() == Some(&profile))
        .cloned()
        .context("selected profile is missing from the built-in catalog")?;
    let initializer_models = models.clone();
    let session_directory = workspace_session_directory(&options.data_dir, &working_dir)?;
    let runtime = Runtime::new(models.clone(), session_directory, move |config, _| {
        let agent = initializer_models
            .configure_agent(base.clone().configure(config)?)
            .map_err(|error| ash_core::AshError::Config(error.to_string()))?;
        initializer_models
            .prepare(agent.model().as_str())
            .map_err(|error| ash_core::AshError::Config(error.to_string()))?;
        Ok(install_skills(
            agent,
            skills.clone(),
            active_skill.as_ref(),
        )?)
    });
    let control = ash_collab::AgentControl::new(runtime, definitions)?;

    Ok(Environment { control, config })
}

/// Resolve a working directory to its canonical, symlink-free absolute path so
/// that every consumer (skills, tools, prompts, session storage) agrees on one
/// identity for the same physical directory.
pub fn canonical_working_dir(working_dir: PathBuf) -> Result<PathBuf> {
    working_dir.canonicalize().with_context(|| {
        format!(
            "cannot resolve working directory: {}",
            working_dir.display()
        )
    })
}

pub fn workspace_session_directory(data_dir: &Path, working_dir: &Path) -> Result<PathBuf> {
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

fn resolve_active_skill(cli: &AppConfig, skills: &[Skill]) -> Result<Option<Skill>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn initialize(
        config: &ash_agent::AgentConfig,
        _: ash_core::SessionIdentity,
    ) -> Result<Agent, ash_core::AshError> {
        Agent::new(ModelId::new("test"), Vec::new()).configure(config)
    }

    #[tokio::test]
    async fn globally_disabled_skills_cannot_be_selected_at_startup() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let skill_path = work.path().join(".agents/skills/fixture");
        std::fs::create_dir_all(&skill_path).unwrap();
        std::fs::write(
            skill_path.join("SKILL.md"),
            "---\nname: fixture\ndescription: fixture skill\n---\nDo fixture work",
        )
        .unwrap();
        std::fs::write(
            data.path().join("model.yaml"),
            "providers: {p: {api_key: key, models: {model: {protocol: openai}}}}",
        )
        .unwrap();
        let options = AppConfig {
            data_dir: data.path().into(),
            skill: Some("fixture".into()),
            ..Default::default()
        };
        let models = Models::load(&options).unwrap();
        let project = Project {
            directory: work.path().into(),
            name: None,
        };
        let enabled = build_environment(&options, models.clone(), "p/model", &project).unwrap();
        let disabled = crate::ExtensionConfiguration {
            disabled_skills: ["fixture".into()].into_iter().collect(),
            ..Default::default()
        };
        let result = build_environment_with_tools(
            &options,
            models,
            "p/model",
            &project,
            Vec::new(),
            &disabled,
        );
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("skill not found: fixture"));
        drop(enabled);
    }

    #[test]
    fn removed_startup_and_skill_models_use_the_first_configured_model() {
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let skill_dir = work.path().join(".agents/skills/old-model");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: old-model\ndescription: Test\nmodel: removed/skill\n---\nkeep these instructions",
        )
        .unwrap();
        std::fs::write(
            data.path().join("model.yaml"),
            "providers: {p: {api_key: test-key, models: {first: {protocol: openai, context_window: 8192}}}}",
        )
        .unwrap();
        let options = AppConfig {
            data_dir: data.path().into(),
            skill: Some("old-model".into()),
            ..Default::default()
        };
        let environment = build_environment(
            &options,
            Models::load(&options).unwrap(),
            "removed/startup",
            &Project {
                directory: work.path().into(),
                name: None,
            },
        )
        .unwrap();
        assert_eq!(environment.config.model.as_str(), "p/first");
        assert_eq!(environment.config.max_context_tokens, 8192);
        let identity = ash_core::SessionIdentity::root(ash_core::SessionId::new());
        let mut saved = environment.config.clone();
        saved.model = ModelId::new("removed/session");
        saved.max_context_tokens = 1024;
        let agent = environment
            .control
            .runtime()
            .initialize(&saved, identity)
            .unwrap();
        assert_eq!(agent.model().as_str(), "p/first");
        assert_eq!(agent.config().max_context_tokens, 8192);
        assert!(agent
            .system_prompt()
            .unwrap()
            .contains("keep these instructions"));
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
                "wait_agent",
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
}
