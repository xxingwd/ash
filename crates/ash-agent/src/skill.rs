use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use ash_core::{define_tool, with_tool_instructions, Tool, ToolError, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;
use tracing::warn;

const SKILL_FILE_LIMIT: usize = 10;
pub const SKILL_TOOL_NAME: &str = "skill";
const SKILL_INSTRUCTIONS: &str = include_str!("../skill.md");
const BUILTINS: [&str; 1] = [include_str!("../skills/skill-creator/SKILL.md")];

#[derive(Deserialize, JsonSchema)]
struct SkillArgs {
    /// Skill name from the available skills list
    name: String,
}

#[derive(Deserialize)]
struct SkillFrontmatter {
    name: String,
    description: String,
    tools: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub(crate) enum SkillSource {
    Embedded,
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub tools: Option<Vec<String>>,
    pub(crate) instructions: String,
    pub(crate) source: SkillSource,
}

impl Skill {
    /// Discover embedded, user, and working-directory skills.
    /// Later scopes override earlier skills with the same name.
    ///
    /// # Errors
    ///
    /// Returns `AshError` when a skill directory cannot be read.
    pub fn discover(working_dir: &Path) -> Result<Vec<Self>, ash_core::AshError> {
        let user_skills = directories::BaseDirs::new()
            .map(|directories| directories.home_dir().join(".agents/skills"));
        Self::discover_from(working_dir, user_skills.as_deref())
    }

    fn discover_from(
        working_dir: &Path,
        user_skills: Option<&Path>,
    ) -> Result<Vec<Self>, ash_core::AshError> {
        let mut skills = Self::builtins()?
            .into_iter()
            .map(|skill| (skill.name.clone(), skill))
            .collect::<BTreeMap<_, _>>();
        let mut load = |directory: &Path| -> Result<(), ash_core::AshError> {
            for skill in Self::load_from_dir(directory)? {
                skills.insert(skill.name.clone(), skill);
            }
            Ok(())
        };

        if let Some(directory) = user_skills {
            load(directory)?;
        }
        load(&working_dir.join(".agents/skills"))?;
        Ok(skills.into_values().collect())
    }

    fn builtins() -> Result<Vec<Self>, ash_core::AshError> {
        BUILTINS
            .iter()
            .map(|content| Self::parse(SkillSource::Embedded, content))
            .collect()
    }

    fn load_from_dir(dir: &Path) -> Result<Vec<Self>, ash_core::AshError> {
        let mut skills = Vec::new();

        if !dir.exists() {
            return Ok(skills);
        }

        let mut paths = Vec::new();
        for entry in std::fs::read_dir(dir)
            .map_err(|e| ash_core::AshError::Config(format!("cannot read skills dir: {e}")))?
        {
            let entry = entry.map_err(|e| ash_core::AshError::Config(e.to_string()))?;
            let path = entry.path();
            if path.is_dir() {
                let skill_path = path.join("SKILL.md");
                if skill_path.is_file() {
                    paths.push(skill_path);
                }
            }
        }
        paths.sort();

        for path in paths {
            match Self::load_file(&path) {
                Ok(skill) => skills.push(skill),
                Err(e) => {
                    warn!("failed to load skill {}: {e}", path.display());
                }
            }
        }

        Ok(skills)
    }

    fn load_file(path: &Path) -> Result<Self, ash_core::AshError> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            ash_core::AshError::Config(format!("cannot read {}: {e}", path.display()))
        })?;

        let path = std::fs::canonicalize(path).map_err(|error| {
            ash_core::AshError::Config(format!("cannot resolve {}: {error}", path.display()))
        })?;
        Self::from_markdown(&path, &content)
    }

    pub fn from_markdown(path: &Path, content: &str) -> Result<Self, ash_core::AshError> {
        Self::parse(SkillSource::File(path.to_path_buf()), content)
    }

    fn parse(source: SkillSource, content: &str) -> Result<Self, ash_core::AshError> {
        let (frontmatter, body) = parse_frontmatter(content)?;
        let metadata: SkillFrontmatter = serde_yaml::from_str(&frontmatter)
            .map_err(|e| ash_core::AshError::Config(format!("invalid skill frontmatter: {e}")))?;
        if metadata.name.is_empty()
            || metadata.name.len() > 64
            || !metadata.name.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        {
            return Err(ash_core::AshError::Config(
                "skill name must be 1–64 lowercase ASCII letters or digits separated by single hyphens"
                    .into(),
            ));
        }
        if let SkillSource::File(path) = &source {
            if path.parent().and_then(Path::file_name) != Some(OsStr::new(&metadata.name)) {
                return Err(ash_core::AshError::Config(format!(
                    "skill name must match its directory: {}",
                    path.display()
                )));
            }
        }
        if metadata.description.trim().is_empty() {
            return Err(ash_core::AshError::Config(
                "skill description must not be empty".into(),
            ));
        }
        if metadata.description.chars().count() > 1024 {
            return Err(ash_core::AshError::Config(
                "skill description must not exceed 1024 characters".into(),
            ));
        }
        Ok(Self {
            name: metadata.name,
            description: metadata.description,
            tools: metadata.tools,
            instructions: body,
            source,
        })
    }

    pub fn activate_tools(&self, mut agent: crate::Agent) -> Result<crate::Agent, ToolError> {
        agent.apply_output(&ToolOutput {
            installed_tools: self.tools.clone().unwrap_or_default(),
            ..Default::default()
        })?;
        Ok(agent)
    }

    #[must_use]
    pub fn instructions(&self) -> &str {
        &self.instructions
    }
}

pub fn install(
    mut agent: crate::Agent,
    mut skills: Vec<Skill>,
    active_skill: Option<&Skill>,
) -> Result<crate::Agent, ToolError> {
    if skills.is_empty() && active_skill.is_none() {
        return Ok(agent);
    }
    if let Some(active) = active_skill {
        if !skills.iter().any(|skill| skill.name == active.name) {
            skills.push(active.clone());
        }
    }
    skills.sort_by(|left, right| left.name.cmp(&right.name));
    if let Some(active) = active_skill {
        agent = active.activate_tools(agent)?;
    }
    agent.installing_tools([tool_with_active(skills, active_skill)?])
}

fn tool_with_active(
    skills: Vec<Skill>,
    active_skill: Option<&Skill>,
) -> Result<Arc<dyn Tool>, ToolError> {
    let instructions = format!(
        "{}\n\n{}",
        SKILL_INSTRUCTIONS.trim(),
        skills_context(&skills, active_skill).unwrap_or_default()
    );
    let active_name = active_skill.map(|skill| skill.name.clone());
    let skills = Arc::new(skills);
    let tool = define_tool(
        SKILL_TOOL_NAME,
        "Load a specialized skill when its description matches the task. The name must match one of the skills listed in the system prompt.",
        move |_ctx, args: SkillArgs| {
            let skills = Arc::clone(&skills);
            let already_active = active_name.as_deref() == Some(args.name.as_str());
            async move {
                // Skill discovery and loading are blocking filesystem walks;
                // run them off the async worker threads.
                tokio::task::spawn_blocking(move || {
                    let text = load_skill(&skills, &args.name, already_active)?;
                    let installed_tools = skills
                        .iter()
                        .find(|skill| skill.name == args.name)
                        .and_then(|skill| skill.tools.clone())
                        .unwrap_or_default();
                    Ok::<_, ToolError>(ToolOutput {
                        text,
                        installed_tools,
                        ..ToolOutput::default()
                    })
                })
                    .await
                    .map_err(|error| {
                        ToolError::Execution(format!("skill loader task failed: {error}"))
                    })?
            }
        },
    )?;
    Ok(with_tool_instructions(tool, instructions))
}

pub(crate) fn skills_context(skills: &[Skill], active_skill: Option<&Skill>) -> Option<String> {
    if skills.is_empty() && active_skill.is_none() {
        return None;
    }
    let mut output = String::from("<skills>\n## Available skills\n");
    if skills.is_empty() {
        output.push_str("- None discovered.\n");
    } else {
        for skill in skills {
            let _ = writeln!(output, "- `{}`: {}", skill.name, skill.description);
        }
    }
    if let Some(skill) = active_skill {
        let _ = writeln!(
            output,
            "\n## Active skill: {}\n\n{}",
            skill.name,
            skill.instructions()
        );
    }
    output.push_str("</skills>");
    Some(output)
}

fn load_skill(skills: &[Skill], name: &str, already_active: bool) -> Result<String, ToolError> {
    let skill = skills
        .iter()
        .find(|skill| skill.name == name)
        .ok_or_else(|| {
            let available = skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if available.is_empty() {
                String::new()
            } else {
                format!(" Available skills: {available}")
            };
            ToolError::Execution(format!("skill not found: {name}.{suffix}"))
        })?;
    let mut output = vec![
        format!("<skill_content name=\"{}\">", skill.name),
        format!("# Skill: {}", skill.name),
        String::new(),
        if already_active {
            "This skill's instructions are already present in the system context.".into()
        } else {
            skill.instructions().trim().to_string()
        },
    ];
    if let SkillSource::File(path) = &skill.source {
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        let files = skill_files(path)?;
        output.extend([
            String::new(),
            format!("Base directory for this skill: {}", directory.display()),
            "Relative paths in this skill are relative to this base directory.".into(),
            "Note: file list is sampled.".into(),
            String::new(),
            "<skill_files>".into(),
        ]);
        output.extend(
            files
                .iter()
                .map(|file| format!("<file>{}</file>", file.display())),
        );
        output.push("</skill_files>".into());
    }
    output.push("</skill_content>".into());
    Ok(output.join("\n"))
}

fn skill_files(source_path: &Path) -> Result<Vec<PathBuf>, ToolError> {
    if source_path.file_name() != Some(OsStr::new("SKILL.md")) {
        return Ok(Vec::new());
    }
    let root = source_path.parent().unwrap_or_else(|| Path::new("."));
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            ToolError::Execution(format!("cannot inspect {}: {error}", path.display()))
        })?;
        if metadata.file_type().is_symlink() || path == source_path {
            continue;
        }
        if metadata.is_file() {
            files.push(path);
            if files.len() == SKILL_FILE_LIMIT {
                return Ok(files);
            }
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        let entries = std::fs::read_dir(&path).map_err(|error| {
            ToolError::Execution(format!(
                "cannot list skill directory {}: {error}",
                path.display()
            ))
        })?;
        let mut paths = entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                ToolError::Execution(format!(
                    "cannot list skill directory {}: {error}",
                    path.display()
                ))
            })?;
        paths.sort_by(|left, right| right.cmp(left));
        pending.extend(paths);
    }
    Ok(files)
}

fn parse_frontmatter(content: &str) -> Result<(String, String), ash_core::AshError> {
    crate::frontmatter::parse(content)
        .map(|(metadata, body)| (metadata.to_string(), body.to_string()))
        .map_err(|error| {
            ash_core::AshError::Config(match error {
                "file must start with ---" => "skill file must start with ---".into(),
                error => error.into(),
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::ModelId;

    #[tokio::test]
    async fn embedded_creator_is_disclosed_and_loads_without_a_source_directory() {
        let root = tempfile::tempdir().unwrap();
        let skills = Skill::discover_from(root.path(), None).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "skill-creator");
        assert!(matches!(skills[0].source, SkillSource::Embedded));
        let agent = install(
            crate::Agent::new(ModelId::new("model"), Vec::new()),
            skills,
            None,
        )
        .unwrap();
        let prompt = agent.system_prompt().unwrap();
        assert!(prompt.contains("`skill-creator`: Create or update an Ash skill"));
        assert!(!prompt.contains("# Create an Ash skill"));
        let output = agent
            .tools()
            .find(|tool| tool.name() == SKILL_TOOL_NAME)
            .unwrap()
            .execute(
                ash_core::ToolContext {
                    session_id: ash_core::SessionId::new(),
                    message_id: ash_core::MessageId::new(),
                    part_id: ash_core::PartId::new(),
                    cancellation: ash_core::CancellationToken::new(),
                    deadline: None,
                },
                serde_json::json!({"name": "skill-creator"}),
            )
            .await
            .unwrap();
        assert!(output.text.contains("# Create an Ash skill"));
        assert!(output.installed_tools.is_empty());
        assert!(!output.text.contains("Base directory for this skill:"));
        assert!(!output.text.contains("<skill_files>"));
        assert!(root.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn user_and_working_directory_skills_override_the_embedded_creator() {
        let root = tempfile::tempdir().unwrap();
        let home_skills = root.path().join("home/.agents/skills");
        let project = root.path().join("project");
        let nested = project.join("src/module");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(project.join(".git"), "gitdir: elsewhere").unwrap();
        write_skill(
            &project.join(".agents/skills"),
            "skill-creator",
            "ignored root creator",
        );
        write_skill(
            &project.join("src/.agents/skills"),
            "skill-creator",
            "ignored parent creator",
        );
        for (directory, instructions) in [
            (home_skills.clone(), "user creator"),
            (nested.join(".agents/skills"), "cwd creator"),
        ] {
            write_skill(&directory, "skill-creator", instructions);
            let skills = Skill::discover_from(&nested, Some(&home_skills)).unwrap();
            assert_eq!(skills.len(), 1);
            assert_eq!(skills[0].instructions(), instructions);
            assert!(matches!(&skills[0].source, SkillSource::File(_)));
            let output = load_skill(&skills, "skill-creator", false).unwrap();
            assert!(output.contains(instructions));
            assert!(output.contains("Base directory for this skill:"));
            assert!(output.contains("<skill_files>"));
        }
    }

    #[tokio::test]
    async fn installed_skill_owns_context_without_repeating_active_body() {
        let skill = Skill {
            name: "example".into(),
            description: "example description".into(),
            tools: None,
            instructions: "specialized rules".into(),
            source: SkillSource::File(PathBuf::from("example.md")),
        };
        let base = crate::Agent::new(ModelId::new("model"), Vec::new());
        let idle = install(base.clone(), vec![skill.clone()], None).unwrap();
        assert!(idle
            .system_prompt()
            .unwrap()
            .contains("example description"));
        assert!(!idle.system_prompt().unwrap().contains("specialized rules"));
        let agent = install(base.clone(), vec![skill.clone()], Some(&skill)).unwrap();
        let prompt = agent.system_prompt().unwrap();
        assert_eq!(prompt.matches("specialized rules").count(), 1);
        let output = agent
            .tools()
            .next()
            .unwrap()
            .execute(
                ash_core::ToolContext {
                    session_id: ash_core::SessionId::new(),
                    message_id: ash_core::MessageId::new(),
                    part_id: ash_core::PartId::new(),
                    cancellation: ash_core::CancellationToken::new(),
                    deadline: None,
                },
                serde_json::json!({"name": "example"}),
            )
            .await
            .unwrap();
        assert!(!output.text.contains("specialized rules"));
        assert!(output.text.contains("already present"));
        assert!(output.text.contains("Base directory"));
        assert!(agent
            .restrict_tools(&[SKILL_TOOL_NAME])
            .system_prompt()
            .is_none());
        assert!(base.system_prompt().is_none());
        assert!(install(base, Vec::new(), None)
            .unwrap()
            .tools()
            .next()
            .is_none());
    }

    #[test]
    fn loads_only_standard_skill_directories_in_stable_order() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join(".agents/skills");
        std::fs::create_dir_all(skills_dir.join("nested")).unwrap();
        std::fs::write(
            skills_dir.join("z-last.md"),
            "---\nname: z-last\ndescription: last\n---\nlast instructions",
        )
        .unwrap();
        std::fs::write(
            skills_dir.join("nested/SKILL.md"),
            "---\nname: nested\ndescription: nested skill\n---\nnested instructions",
        )
        .unwrap();

        let skills = Skill::load_from_dir(&skills_dir).unwrap();

        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["nested"]
        );
        assert_eq!(skills[0].instructions(), "nested instructions");
        assert!(
            matches!(&skills[0].source, SkillSource::File(path) if path.ends_with("nested/SKILL.md"))
        );
    }

    #[test]
    fn discovers_only_user_and_working_directory_skills() {
        let root = tempfile::tempdir().unwrap();
        let home_skills = root.path().join("home/.agents/skills");
        let project = root.path().join("project");
        let nested = project.join("src/module");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        write_skill(&home_skills, "review", "user review");
        write_skill(
            &project.join(".agents/skills"),
            "release",
            "project release",
        );
        write_skill(
            &project.join("src/.agents/skills"),
            "parent",
            "parent instructions",
        );
        write_skill(&nested.join(".agents/skills"), "review", "project review");

        let skills = Skill::discover_from(&nested, Some(&home_skills)).unwrap();

        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["review", "skill-creator"]
        );
        assert_eq!(skills[0].instructions(), "project review");
    }

    #[test]
    fn rejects_missing_or_blank_required_metadata() {
        for metadata in [
            "description: useful",
            "name: example",
            "name: ''\ndescription: useful",
            "name: '  '\ndescription: useful",
            "name: example\ndescription: ''",
            "name: example\ndescription: '  '",
        ] {
            let error = Skill::from_markdown(
                Path::new("example/SKILL.md"),
                &format!("---\n{metadata}\n---\nInstructions"),
            )
            .unwrap_err();
            assert!(matches!(error, ash_core::AshError::Config(_)), "{metadata}");
        }
    }

    #[test]
    fn limits_description_by_characters_rather_than_bytes() {
        for (length, accepted) in [(1024, true), (1025, false)] {
            let content = format!(
                "---\nname: example\ndescription: {}\n---\nInstructions",
                "字".repeat(length)
            );
            let result = Skill::from_markdown(Path::new("example/SKILL.md"), &content);
            assert_eq!(result.is_ok(), accepted);
            if accepted {
                assert_eq!(result.unwrap().description.chars().count(), length);
            }
        }
    }

    #[test]
    fn rejects_nonstandard_names_and_mismatched_directories() {
        for name in [
            "Legacy_Name",
            "UPPER",
            "bad name",
            "技能",
            "-start",
            "end-",
            "two--hyphens",
        ] {
            assert!(
                Skill::from_markdown(
                    &Path::new(name).join("SKILL.md"),
                    &format!("---\nname: {name}\ndescription: useful\n---\nInstructions"),
                )
                .is_err(),
                "{name}"
            );
        }
        for (length, accepted) in [(64, true), (65, false)] {
            let name = "a".repeat(length);
            assert_eq!(
                Skill::from_markdown(
                    &Path::new(&name).join("SKILL.md"),
                    &format!("---\nname: {name}\ndescription: useful\n---\nInstructions"),
                )
                .is_ok(),
                accepted
            );
        }
        let root = tempfile::tempdir().unwrap();
        write_skill(root.path(), "directory-name", "Instructions");
        std::fs::write(
            root.path().join("directory-name/SKILL.md"),
            "---\nname: different-name\ndescription: useful\n---\nInstructions",
        )
        .unwrap();
        assert!(Skill::load_file(&root.path().join("directory-name/SKILL.md")).is_err());
        assert!(Skill::load_from_dir(root.path()).unwrap().is_empty());
    }

    #[test]
    fn invalid_disk_skills_do_not_block_discovery_or_override_valid_skills() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join(".agents/skills");
        write_skill(&skills_dir, "skill-creator", "invalid creator");
        std::fs::write(
            skills_dir.join("skill-creator/SKILL.md"),
            "---\nname: skill-creator\ndescription: '  '\n---\ninvalid creator",
        )
        .unwrap();
        write_skill(&skills_dir, "review", "valid review");
        let skills = Skill::discover_from(root.path(), None).unwrap();
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].instructions(), "valid review");
        assert!(matches!(skills[1].source, SkillSource::Embedded));
    }

    #[test]
    fn runtime_tool_loads_instructions_and_resource_files() {
        let root = tempfile::tempdir().unwrap();
        let skill_dir = root.path().join(".agents/skills/review");
        std::fs::create_dir_all(skill_dir.join("references")).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: review\ndescription: review code\n---\nReview carefully.",
        )
        .unwrap();
        std::fs::write(skill_dir.join("references/checklist.md"), "checklist").unwrap();
        let skills = Skill::load_from_dir(&root.path().join(".agents/skills")).unwrap();

        let output = load_skill(&skills, "review", false).unwrap();

        assert!(output.contains("<skill_content name=\"review\">"));
        assert!(output.contains("Review carefully."));
        assert!(output.contains(&skill_dir.display().to_string()));
        assert!(output.contains(
            &skill_dir
                .join("references/checklist.md")
                .display()
                .to_string()
        ));
        assert!(!output.contains("SKILL.md</file>"));
    }

    #[test]
    fn runtime_tool_exposes_only_its_name_argument() {
        let definition = tool_with_active(Vec::new(), None).unwrap().definition();
        let properties = definition.parameters_schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();

        assert_eq!(properties, ["name"]);
        assert_eq!(
            definition.parameters_schema["required"],
            serde_json::json!(["name"])
        );
    }

    #[test]
    fn runtime_tool_reports_available_skills_for_unknown_names() {
        let skill = Skill {
            name: "review".into(),
            description: "review code".into(),
            tools: None,
            instructions: "Review carefully.".into(),
            source: SkillSource::File(PathBuf::from(".agents/skills/review/SKILL.md")),
        };

        let error = load_skill(&[skill], "missing", false).unwrap_err();

        assert!(error.to_string().contains("Available skills: review"));
    }

    #[test]
    fn frontmatter_delimiters_must_occupy_their_own_line() {
        let content = "---\nname: review\ndescription: Keep --- intact\n---\nInstructions";

        let (frontmatter, body) = parse_frontmatter(content).unwrap();

        assert!(frontmatter.contains("Keep --- intact"));
        assert_eq!(body, "Instructions");
    }

    fn write_skill(root: &Path, name: &str, instructions: &str) {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} skill\n---\n{instructions}"),
        )
        .unwrap();
    }
}
