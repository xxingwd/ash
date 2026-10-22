use std::path::Path;

use chrono::Local;

pub const BASE_INSTRUCTIONS: &str = include_str!("../prompt.md");

#[derive(Debug, Clone)]
pub struct PromptContext {
    environment: String,
    working_dir: std::path::PathBuf,
    global_dir: Option<std::path::PathBuf>,
    global: Option<crate::agents::AgentsFile>,
    local: Option<crate::agents::AgentsFile>,
}

impl PromptContext {
    pub fn load(working_dir: &Path) -> Result<Self, ash_core::AshError> {
        Self::load_from(working_dir, ash_core::user_agents_dir().as_deref())
    }

    pub(crate) fn load_from(
        working_dir: &Path,
        global_dir: Option<&Path>,
    ) -> Result<Self, ash_core::AshError> {
        let working_dir = std::fs::canonicalize(working_dir).map_err(|error| {
            ash_core::AshError::Config(format!(
                "cannot resolve working directory {}: {error}",
                working_dir.display()
            ))
        })?;
        let global = read_agents(global_dir)?;
        let local = read_agents(Some(&working_dir))?.filter(|instruction| {
            global
                .as_ref()
                .is_none_or(|global| global.path != instruction.path)
        });
        Ok(Self {
            environment: environment_context(&working_dir),
            working_dir,
            global_dir: global_dir.map(Path::to_path_buf),
            global,
            local,
        })
    }

    pub(crate) fn reload(&self) -> Result<Self, ash_core::AshError> {
        Self::load_from(&self.working_dir, self.global_dir.as_deref())
    }

    pub(crate) fn environment(&self) -> &str {
        &self.environment
    }

    pub(crate) fn instructions(&self) -> impl Iterator<Item = String> + '_ {
        self.global
            .iter()
            .chain(&self.local)
            .map(crate::agents::AgentsFile::render)
    }
}

fn read_agents(
    directory: Option<&Path>,
) -> Result<Option<crate::agents::AgentsFile>, ash_core::AshError> {
    directory
        .map(crate::agents::read)
        .transpose()
        .map(Option::flatten)
        .map_err(Into::into)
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
    fn loads_bounded_working_directory_rules() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("AGENTS.md"), "你".repeat(30_000)).unwrap();
        let instructions = PromptContext::load_from(directory.path(), None)
            .unwrap()
            .instructions()
            .collect::<Vec<_>>();
        assert_eq!(instructions.len(), 1);
        assert!(instructions[0].contains("truncated at 64 KiB"));
    }

    #[test]
    fn loads_global_then_only_the_working_directory() {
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

        let context = PromptContext::load_from(&nested, Some(&global)).unwrap();
        let instructions = context.instructions().collect::<Vec<_>>();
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

    #[test]
    fn skips_global_instructions_when_the_user_directory_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("AGENTS.md"), "cwd rules").unwrap();
        let context = PromptContext::load_from(directory.path(), None).unwrap();
        let instructions = context.instructions().collect::<Vec<_>>();
        assert_eq!(instructions.len(), 1);
        assert!(instructions[0].contains("cwd rules"));
        assert!(instructions[0].starts_with("Instructions from "));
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
                PromptContext::load_from(&nested, Some(&root.path().join("global"))).unwrap(),
            );
        let prompt = crate::install_skills(agent, vec![skill.clone()], Some(&skill))
            .unwrap()
            .system_prompt()
            .unwrap();

        assert!(prompt.contains("<environment_context>"));
        assert!(prompt.contains("The current directory is the path in <cwd>."));
        assert!(prompt.contains("Do not change directories inside a command."));
        assert!(prompt.contains("nested rules"));
        assert!(!prompt.contains("project rules"));
        assert!(!prompt.contains("outside rules"));
        assert!(!prompt.contains("ignored override"));
        assert!(!prompt.contains("Use the `skill` tool to load a skill"));
        assert!(prompt.contains("`review`: review description"));
        assert!(!prompt.contains(".agents/skills/review/SKILL.md"));
        assert!(prompt.contains("## Active skill: review"));
        assert!(prompt.contains("review carefully"));
    }

    #[test]
    fn composes_role_tools_and_working_directory_rules_in_order() {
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
                PromptContext::load_from(&nested, Some(&root.path().join("global"))).unwrap(),
            )
            .installing_tools([ash_core::with_tool_instructions(tool, "tool rules")])
            .unwrap();
        let prompt = agent.system_prompt().unwrap();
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
        assert_eq!(agent.clone().system_prompt(), Some(prompt));
    }
}
