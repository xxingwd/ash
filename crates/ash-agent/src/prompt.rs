use std::path::Path;

use ash_core::{
    AshError, ContextUpdate, EnvironmentContext, Extension, PrepareContext, PrepareOutput,
};
use chrono::Local;

pub const BASE_INSTRUCTIONS: &str = include_str!("../prompt.md");

#[derive(Debug, Clone)]
pub struct PromptContext {
    working_dir: std::path::PathBuf,
}

impl PromptContext {
    pub fn load(working_dir: &Path) -> Result<Self, ash_core::AshError> {
        let working_dir = std::fs::canonicalize(working_dir).map_err(|error| {
            ash_core::AshError::config(
                format!("cannot resolve working directory {}", working_dir.display()),
                error,
            )
        })?;
        Ok(Self { working_dir })
    }

    pub(crate) fn reload(&self) -> Result<Self, ash_core::AshError> {
        Self::load(&self.working_dir)
    }

    pub fn working_directory(&self) -> &Path {
        &self.working_dir
    }
}

#[async_trait::async_trait]
impl Extension for PromptContext {
    fn id(&self) -> &str {
        "environment"
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let now = Local::now();
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Environment {
                environment: EnvironmentContext {
                    cwd: self.working_dir.to_string_lossy().into_owned(),
                    date: now.format("%Y-%m-%d").to_string(),
                    utc_offset: now.format("%:z").to_string(),
                    os: std::env::consts::OS.into(),
                    arch: std::env::consts::ARCH.into(),
                },
            }],
            tools: None,
        })
    }
}

/// Fixed session instructions use the same contribution path as live modules.
pub(crate) struct PromptInstructions {
    pub source: &'static str,
    pub text: Option<String>,
}

#[async_trait::async_trait]
impl Extension for PromptInstructions {
    fn id(&self) -> &str {
        self.source
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Section {
                source: self.source.into(),
                key: "guidance".into(),
                text: self.text.clone(),
            }],
            tools: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Skill;

    async fn instructions(context: &PromptContext, global: Option<&Path>) -> Vec<String> {
        use ash_core::Extension;
        let cancellation = ash_core::CancellationToken::new();
        let output = crate::Instructions::new(global.map(Path::to_path_buf))
            .prepare(&ash_core::PrepareContext {
                session_id: ash_core::SessionId::new(),
                message_id: ash_core::MessageId::new(),
                working_directory: context.working_directory(),
                cancellation: &cancellation,
                boundary: ash_core::PrepareBoundary::Start,
            })
            .await
            .unwrap();
        match output.sections.as_slice() {
            [ContextUpdate::Instructions { files }] => files
                .iter()
                .map(|file| format!("Instructions from {}:\n{}", file.path, file.body))
                .collect(),
            _ => panic!("expected instructions"),
        }
    }

    struct PreparedSkills(PrepareOutput);

    #[async_trait::async_trait]
    impl Extension for PreparedSkills {
        fn id(&self) -> &str {
            "skills"
        }

        async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
            Ok(self.0.clone())
        }
    }

    fn skill(path: &Path, name: &str, instructions: &str) -> Skill {
        Skill {
            name: name.to_string(),
            description: format!("{name} description"),
            tools: None,
            instructions: instructions.to_string(),
            source: crate::skill::SkillSource::File(path.to_path_buf()),
        }
    }

    #[tokio::test]
    async fn loads_bounded_working_directory_rules() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("AGENTS.md"), "你".repeat(30_000)).unwrap();
        let context = PromptContext::load(directory.path()).unwrap();
        let instructions = instructions(&context, None).await;
        assert_eq!(instructions.len(), 1);
        assert!(instructions[0].contains("truncated at 64 KiB"));
    }

    #[tokio::test]
    async fn loads_global_then_only_the_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let global = root.path().join("global");
        let project = root.path().join("project");
        let nested = project.join("nested");
        std::fs::create_dir(&global).unwrap();
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(nested.join("deeper")).unwrap();
        std::fs::write(global.join("AGENTS.md"), "global rules").unwrap();
        std::fs::write(project.join("AGENTS.md"), "project rules").unwrap();
        std::fs::write(nested.join("AGENTS.md"), "current rules").unwrap();
        std::fs::write(nested.join("deeper/AGENTS.md"), "deeper rules").unwrap();

        let context = PromptContext::load(&nested).unwrap();
        let instructions = instructions(&context, Some(&global)).await;
        assert_eq!(instructions.len(), 2);
        assert!(instructions[0].starts_with(&format!(
            "Instructions from {}:",
            global.join("AGENTS.md").display()
        )));
        assert!(instructions[0].contains("global rules"));
        assert!(instructions[1].starts_with(&format!(
            "Instructions from {}:",
            nested.join("AGENTS.md").display()
        )));
        assert!(instructions[1].contains("current rules"));
        assert!(!instructions.join("\n").contains("apply only"));
        let combined = instructions.join("\n");
        assert!(!combined.contains("project rules"));
        assert!(!combined.contains("deeper rules"));
    }

    #[tokio::test]
    async fn skips_global_instructions_when_the_user_directory_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("AGENTS.md"), "cwd rules").unwrap();
        let context = PromptContext::load(directory.path()).unwrap();
        let instructions = instructions(&context, None).await;
        assert_eq!(instructions.len(), 1);
        assert!(instructions[0].contains("cwd rules"));
        assert!(instructions[0].starts_with("Instructions from "));
    }

    #[tokio::test]
    async fn builds_environment_agents_and_skills_context() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let nested = project.join("nested");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.path().join("AGENTS.md"), "outside rules").unwrap();
        std::fs::write(project.join("AGENTS.md"), "project rules").unwrap();
        std::fs::write(nested.join("AGENTS.md"), "nested rules").unwrap();
        std::fs::write(nested.join("AGENTS.override.md"), "ignored override").unwrap();
        let skill_path = project.join(".agents/skills/review/SKILL.md");
        let skill = skill(&skill_path, "review", "review carefully");

        let agent = crate::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .configure(&crate::AgentConfig::new(
                ash_core::ModelId::new("test"),
                None,
                Some(BASE_INSTRUCTIONS.into()),
            ))
            .unwrap()
            .with_prompt_context(PromptContext::load(&nested).unwrap())
            .with_extensions(vec![
                std::sync::Arc::new(crate::Instructions::new(Some(root.path().join("global")))),
                std::sync::Arc::new(PreparedSkills(
                    Skill::prepare(vec![skill.clone()], Some(&skill.name)).unwrap(),
                )),
            ]);
        let prompt = crate::extension::test_context(&agent).await.unwrap();

        assert!(prompt.contains("<environment_context>"));
        assert!(prompt.contains(&format!("<cwd>{}</cwd>", nested.display())));
        assert!(prompt.contains("<current_date>"));
        assert!(prompt.contains("<utc_offset>"));
        assert!(prompt.contains(&format!("<os>{}</os>", std::env::consts::OS)));
        assert!(prompt.contains(&format!("<arch>{}</arch>", std::env::consts::ARCH)));
        assert!(!prompt.contains("<shell>"));
        assert!(!prompt.contains("Do not change directories inside a command."));
        assert!(prompt.contains("nested rules"));
        assert!(!prompt.contains("project rules"));
        assert!(!prompt.contains("outside rules"));
        assert!(!prompt.contains("ignored override"));
        assert!(!prompt.contains("Use the `skill` tool to load a skill"));
        assert!(prompt.contains("`review`: review description"));
        assert!(prompt.contains(".agents/skills/review/SKILL.md"));
        assert!(prompt.contains("## Active skill: review"));
        assert!(prompt.contains("review carefully"));
    }

    #[tokio::test]
    async fn composes_role_directory_rules_and_module_guidance_in_source_order() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("nested");
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(root.path().join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(nested.join("AGENTS.md"), "nested rules").unwrap();
        let tool = ash_core::define_tool("example", "example", |_, ()| async { Ok("ok") }).unwrap();
        let agent = crate::Agent::new(ash_core::ModelId::new("model"), vec![tool])
            .configure(&crate::AgentConfig::new(
                ash_core::ModelId::new("model"),
                Some(
                    crate::Profile::parse("test", "---\ndescription: test\n---\nrole rules")
                        .unwrap(),
                ),
                Some("explicit rules".into()),
            ))
            .unwrap()
            .with_prompt_context(PromptContext::load(&nested).unwrap())
            .with_extensions(vec![
                std::sync::Arc::new(PromptInstructions {
                    source: "example",
                    text: Some("tool rules".into()),
                }),
                std::sync::Arc::new(crate::Instructions::new(Some(root.path().join("global")))),
            ]);
        let prompt = crate::extension::test_context(&agent).await.unwrap();
        let positions = [
            "explicit rules",
            "role rules",
            "<environment_context>",
            "nested rules",
            "tool rules",
        ]
        .map(|section| prompt.find(section).unwrap());
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!prompt.contains("root rules"));
        assert!(prompt.contains(&nested.to_string_lossy().to_string()));
        assert!(!agent
            .clone()
            .system_prompt()
            .unwrap()
            .contains("nested rules"));
    }
}
