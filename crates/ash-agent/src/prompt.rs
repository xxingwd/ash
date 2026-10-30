use std::path::Path;

use ash_core::escape_xml;
use chrono::Local;

pub const BASE_INSTRUCTIONS: &str = include_str!("../prompt.md");

#[derive(Debug, Clone)]
pub struct PromptContext {
    environment: String,
    working_dir: std::path::PathBuf,
}

impl PromptContext {
    pub fn load(working_dir: &Path) -> Result<Self, ash_core::AshError> {
        let working_dir = std::fs::canonicalize(working_dir).map_err(|error| {
            ash_core::AshError::Config(format!(
                "cannot resolve working directory {}: {error}",
                working_dir.display()
            ))
        })?;
        Ok(Self {
            environment: environment_context(&working_dir),
            working_dir,
        })
    }

    pub(crate) fn reload(&self) -> Result<Self, ash_core::AshError> {
        Self::load(&self.working_dir)
    }

    pub fn working_directory(&self) -> &Path {
        &self.working_dir
    }

    pub(crate) fn environment(&self) -> &str {
        &self.environment
    }
}

fn environment_context(working_dir: &Path) -> String {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "unknown".to_string());
    let now = Local::now();
    format!(
        "<environment_context>\n  <cwd>{}</cwd>\n  <shell>{}</shell>\n  \
         <current_date>{}</current_date>\n  <timezone>{}</timezone>\n  <os>{}</os>\n  \
         <arch>{}</arch>\n  The current directory is the path in <cwd>. Relative paths \
         resolve against it. Bash starts there on every call. Omit a directory parameter \
         to use it. Do not change directories inside a command.\n</environment_context>",
        escape_xml(&working_dir.to_string_lossy()),
        escape_xml(&shell),
        now.format("%Y-%m-%d"),
        now.format("%:z"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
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
        match output {
            ash_core::PrepareOutput::Instructions { files } => files
                .iter()
                .map(|file| format!("Instructions from {}:\n{}", file.path, file.body))
                .collect(),
            _ => panic!("expected instructions"),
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
            .with_extensions(vec![std::sync::Arc::new(crate::Instructions::new(Some(
                root.path().join("global"),
            )))]);
        let ash_core::PrepareOutput::Skills {
            catalog,
            active,
            tools,
        } = Skill::prepare(vec![skill.clone()], Some(&skill.name)).unwrap()
        else {
            panic!("expected skill contribution")
        };
        let updates = [
            ash_core::ContextUpdate::SkillCatalog { entries: catalog },
            ash_core::ContextUpdate::ActiveSkill { skill: active },
        ];
        let context = ash_core::EffectiveContext::from_iter(&updates);
        let mut capabilities = crate::capabilities::Capabilities::new(&agent);
        capabilities
            .refresh(
                &agent,
                vec![(ash_core::ExtensionKind::Skills, tools.unwrap())],
                &context,
            )
            .unwrap();
        let prompt = format!(
            "{}\n{}\n{}",
            agent.prompt_with_tools(capabilities.tools()).unwrap(),
            crate::extension::test_context(&agent).await.unwrap(),
            context
                .iter()
                .map(|update| update.model_input().text())
                .collect::<Vec<_>>()
                .join("\n")
        );

        assert!(prompt.contains("<environment_context>"));
        assert!(prompt.contains("The current directory is the path in <cwd>."));
        assert!(prompt.contains("Do not change directories inside a command."));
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
    async fn composes_role_tools_and_working_directory_rules_in_order() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("nested");
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::create_dir(&nested).unwrap();
        std::fs::write(root.path().join("AGENTS.md"), "root rules").unwrap();
        std::fs::write(nested.join("AGENTS.md"), "nested rules").unwrap();
        let tool = ash_core::define_tool("example", "example", |_, ()| async { Ok("ok") }).unwrap();
        let agent = crate::Agent::new(ash_core::ModelId::new("model"), Vec::new())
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
            .with_extensions(vec![std::sync::Arc::new(crate::Instructions::new(Some(
                root.path().join("global"),
            )))])
            .installing_tools([ash_core::with_tool_instructions(tool, "tool rules")])
            .unwrap();
        let prompt = format!(
            "{}\n{}",
            agent.system_prompt().unwrap(),
            crate::extension::test_context(&agent).await.unwrap()
        );
        let positions = [
            "explicit rules",
            "role rules",
            "<environment_context>",
            "tool rules",
            "nested rules",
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
