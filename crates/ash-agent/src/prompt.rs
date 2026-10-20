use ash_core::RepositoryInstruction;
use std::path::Path;

use chrono::Local;

pub const BASE_INSTRUCTIONS: &str = include_str!("../prompt.md");

#[derive(Debug, Clone)]
pub struct PromptContext {
    environment: String,
    working_dir: std::path::PathBuf,
    global_dir: std::path::PathBuf,
    global: Option<RepositoryInstruction>,
    repository: Vec<RepositoryInstruction>,
}

impl PromptContext {
    pub fn load(working_dir: &Path) -> Result<Self, ash_core::AshError> {
        Self::load_from(working_dir, &ash_core::ash_data_dir())
    }

    pub(crate) fn load_from(
        working_dir: &Path,
        global_dir: &Path,
    ) -> Result<Self, ash_core::AshError> {
        let working_dir = std::fs::canonicalize(working_dir).map_err(|error| {
            ash_core::AshError::Config(format!(
                "cannot resolve working directory {}: {error}",
                working_dir.display()
            ))
        })?;
        let global = crate::repository::read_instruction(global_dir)?;
        Ok(Self {
            environment: environment_context(&working_dir),
            working_dir: working_dir.clone(),
            global_dir: global_dir.to_path_buf(),
            repository: load_agents_instructions(&working_dir)?
                .into_iter()
                .filter(|instruction| {
                    global
                        .as_ref()
                        .is_none_or(|global| global.path != instruction.path)
                })
                .collect(),
            global,
        })
    }

    pub(crate) fn reload(&self) -> Result<Self, ash_core::AshError> {
        Self::load_from(&self.working_dir, &self.global_dir)
    }

    pub(crate) fn environment(&self) -> &str {
        &self.environment
    }

    pub(crate) fn instructions(&self) -> impl Iterator<Item = String> + '_ {
        self.global
            .iter()
            .map(|instruction| {
                format!(
                    "Global instructions from {}:\n{}",
                    instruction.path.display(),
                    instruction.content
                )
            })
            .chain(self.repository.iter().map(RepositoryInstruction::render))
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

fn load_agents_instructions(
    working_dir: &Path,
) -> Result<Vec<RepositoryInstruction>, ash_core::AshError> {
    crate::repository::project_directories(working_dir)
        .iter()
        .map(|directory| crate::repository::read_instruction(directory))
        .collect::<Result<Vec<_>, _>>()
        .map(|rules| rules.into_iter().flatten().collect())
        .map_err(Into::into)
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Skill;

    fn skill(path: &Path, name: &str, instructions: &str) -> Skill {
        Skill {
            name: name.to_string(),
            description: format!("{name} description"),
            tools: None,
            instructions: instructions.to_string(),
            source: crate::skill::SkillSource::File(path.to_path_buf()),
        }
    }

    #[test]
    fn startup_loads_bounded_project_rules() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("AGENTS.md"), "你".repeat(30_000)).unwrap();
        let startup = load_agents_instructions(directory.path()).unwrap();
        let discovered = crate::repository::read_instruction(directory.path())
            .unwrap()
            .unwrap();
        assert_eq!(startup, vec![discovered]);
        assert!(startup[0].content.contains("truncated at 64 KiB"));
    }

    #[test]
    fn loads_global_then_project_rules_only_through_current_directory() {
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

        let context = PromptContext::load_from(&nested, &global).unwrap();
        let instructions = context.instructions().collect::<Vec<_>>();
        assert_eq!(instructions.len(), 3);
        assert!(instructions[0].contains("global rules"));
        assert!(!instructions[0].contains("apply only"));
        assert!(instructions[1].contains("project rules"));
        assert!(instructions[2].contains("current rules"));
        assert!(!instructions.join("\n").contains("deeper rules"));
    }

    #[test]
    fn builds_environment_agents_and_skills_context() {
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
            .with_prompt_context(
                PromptContext::load_from(&nested, &root.path().join("global")).unwrap(),
            );
        let prompt = crate::install_skills(agent, vec![skill.clone()], Some(&skill))
            .unwrap()
            .system_prompt()
            .unwrap();

        assert!(prompt.contains("<environment_context>"));
        assert!(prompt.contains("The current directory is the path in <cwd>."));
        assert!(prompt.contains("Do not change directories inside a command."));
        assert!(prompt.contains("project rules"));
        assert!(prompt.contains("nested rules"));
        assert!(!prompt.contains("outside rules"));
        assert!(!prompt.contains("ignored override"));
        assert!(prompt.find("project rules") < prompt.find("nested rules"));
        assert!(!prompt.contains("Use the `skill` tool to load a skill"));
        assert!(prompt.contains("`review`: review description"));
        assert!(!prompt.contains(".agents/skills/review/SKILL.md"));
        assert!(prompt.contains("## Active skill: review"));
        assert!(prompt.contains("review carefully"));
    }

    #[test]
    fn composes_explicit_role_tools_and_scoped_repository_in_order() {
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
            .with_prompt_context(
                PromptContext::load_from(&nested, &root.path().join("global")).unwrap(),
            )
            .installing_tools([ash_core::with_tool_instructions(tool, "tool rules")])
            .unwrap();
        let prompt = agent.system_prompt().unwrap();
        let positions = [
            "explicit rules",
            "role rules",
            "<environment_context>",
            "tool rules",
            "root rules",
            "nested rules",
        ]
        .map(|section| prompt.find(section).unwrap());
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(prompt.contains(&nested.to_string_lossy().to_string()));
        assert_eq!(agent.clone().system_prompt(), Some(prompt));
    }
}
