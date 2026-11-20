use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

use ash_core::{
    define_tool, ContextUpdate, Tool, ToolContribution, ToolError, ToolOutput, ToolPolicy,
};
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
        let user_skills = ash_core::user_agents_dir().map(|dir| dir.join("skills"));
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
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(ash_core::AshError::config(
                    format!("cannot read skills dir {}", dir.display()),
                    error,
                ));
            }
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| ash_core::AshError::Config(e.into()))?;
            let path = entry.path();
            if path.is_dir() {
                let skill_path = path.join("SKILL.md");
                if skill_path.is_file() {
                    paths.push(skill_path);
                }
            }
        }
        paths.sort();

        let mut skills = Vec::new();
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
            ash_core::AshError::config(format!("cannot read {}", path.display()), e)
        })?;

        let path = std::fs::canonicalize(path).map_err(|error| {
            ash_core::AshError::config(format!("cannot resolve {}", path.display()), error)
        })?;
        let skill = Self::from_markdown(&path, &content)?;
        if path.parent().and_then(Path::file_name) != Some(OsStr::new(&skill.name)) {
            return Err(ash_core::AshError::Config(
                format!("skill name must match its directory: {}", path.display()).into(),
            ));
        }
        Ok(skill)
    }

    /// Parse and validate a manifest before installation; discovery also checks its directory name.
    pub fn from_markdown(path: &Path, content: &str) -> Result<Self, ash_core::AshError> {
        Self::parse(SkillSource::File(path.to_path_buf()), content)
    }

    fn parse(source: SkillSource, content: &str) -> Result<Self, ash_core::AshError> {
        let (frontmatter, body) = parse_frontmatter(content)?;
        let metadata: SkillFrontmatter = serde_yaml::from_str(&frontmatter)
            .map_err(|e| ash_core::AshError::config("invalid skill frontmatter", e))?;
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

    fn catalog_entry(&self) -> ash_core::SkillEntry {
        ash_core::SkillEntry {
            name: self.name.clone(),
            description: self.description.clone(),
            tools: self.tools.clone().unwrap_or_default(),
        }
    }
    fn active_context(&self) -> ash_core::ActiveSkill {
        ash_core::ActiveSkill {
            name: self.name.clone(),
            source: match &self.source {
                SkillSource::Embedded => None,
                SkillSource::File(path) => Some(path.display().to_string()),
            },
            body: self.instructions.clone(),
            tools: self.tools.clone().unwrap_or_default(),
        }
    }
    /// Build the catalog, selected skill and loader from one discovered skill set.
    /// Tools become available only after Runner validates and confirms this output.
    pub fn prepare(
        skills: Vec<Self>,
        active: Option<&str>,
    ) -> Result<ash_core::PrepareOutput, ToolError> {
        let selected = active
            .map(|name| {
                skills
                    .iter()
                    .find(|skill| skill.name == name)
                    .ok_or_else(|| ToolError::Execution(format!("skill not found: {name}")))
            })
            .transpose()?;
        let catalog = skills.iter().map(Self::catalog_entry).collect();
        let active_context = selected.map(Self::active_context);
        let tools = if skills.is_empty() {
            Vec::new()
        } else {
            vec![tool_with_active(skills, active)?]
        };
        let guidance = (!tools.is_empty()).then(|| SKILL_INSTRUCTIONS.trim().to_owned());
        Ok(ash_core::PrepareOutput {
            sections: vec![
                ContextUpdate::SkillCatalog { entries: catalog },
                ContextUpdate::ActiveSkill {
                    skill: active_context,
                },
                ContextUpdate::Section {
                    source: "skills".into(),
                    key: "guidance".into(),
                    text: guidance,
                },
            ],
            tools: Some(ToolContribution {
                tools,
                policy: ToolPolicy::Skill,
            }),
        })
    }

    #[must_use]
    pub fn instructions(&self) -> &str {
        &self.instructions
    }
}

fn tool_with_active(
    skills: Vec<Skill>,
    active_skill: Option<&str>,
) -> Result<Arc<dyn Tool>, ToolError> {
    let active_name = active_skill.map(str::to_owned);
    let skills = Arc::new(skills);
    let tool = define_tool(
        SKILL_TOOL_NAME,
        "Load a specialized skill when its description matches the task. The name must match the current skill catalog.",
        move |_ctx, args: SkillArgs| {
            let skills = Arc::clone(&skills);
            let already_active = active_name.as_deref() == Some(args.name.as_str());
            async move {
                // Skill discovery and loading are blocking filesystem walks;
                // run them off the async worker threads.
                tokio::task::spawn_blocking(move || {
                    let skill = find_skill(&skills, &args.name)?;
                    let text = load_skill(skill, already_active)?;
                    let tools = skill.tools.clone().unwrap_or_default();
                    Ok::<_, ToolError>(ToolOutput {
                        text,
                        effects: vec![ash_core::ToolEffect::SkillLoaded { name: args.name, tools }],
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
    Ok(tool)
}

fn find_skill<'a>(skills: &'a [Skill], name: &str) -> Result<&'a Skill, ToolError> {
    skills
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
        })
}

fn load_skill(skill: &Skill, already_active: bool) -> Result<String, ToolError> {
    let mut output = vec![
        format!(
            "<skill_content name=\"{}\">",
            ash_core::escape_xml(&skill.name)
        ),
        format!("# Skill: {}", ash_core::escape_xml(&skill.name)),
        String::new(),
        if already_active {
            "This skill's instructions are already present in the active skill context.".into()
        } else {
            skill.instructions().trim().to_string()
        },
    ];
    if let SkillSource::File(path) = &skill.source {
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        let files = skill_files(path)?;
        output.extend([
            String::new(),
            format!(
                "Base directory for this skill: {}",
                ash_core::escape_xml(&directory.to_string_lossy())
            ),
            "Relative paths in this skill are relative to this base directory.".into(),
            "Note: file list is sampled.".into(),
            String::new(),
            "<skill_files>".into(),
        ]);
        output.extend(files.iter().map(|file| {
            format!(
                "<file>{}</file>",
                ash_core::escape_xml(&file.to_string_lossy())
            )
        }));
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
            ash_core::AshError::Config(
                (match error {
                    "file must start with ---" => "skill file must start with ---",
                    error => error,
                })
                .into(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::EffectiveContext;

    fn prepared_skills(
        skills: Vec<Skill>,
        active: Option<&str>,
    ) -> (EffectiveContext, Vec<Arc<dyn Tool>>) {
        let output = Skill::prepare(skills, active).unwrap();
        let records = output
            .sections
            .into_iter()
            .map(ash_core::ContextRecord::new)
            .collect::<Vec<_>>();
        (
            EffectiveContext::from_iter(&records),
            output.tools.unwrap().tools,
        )
    }

    #[test]
    fn guidance_is_a_section_instead_of_tool_metadata() {
        let output = Skill::prepare(Skill::builtins().unwrap(), None).unwrap();
        assert!(output.sections.iter().any(|section| matches!(
            section,
            ContextUpdate::Section { source, key, text: Some(text) }
                if source == "skills" && key == "guidance" && text == SKILL_INSTRUCTIONS.trim()
        )));
        assert_eq!(output.tools.unwrap().policy, ToolPolicy::Skill);
    }

    #[test]
    fn an_empty_catalog_revokes_guidance_and_the_loader() {
        let output = Skill::prepare(vec![], None).unwrap();
        assert!(output.sections.iter().any(|section| matches!(
            section,
            ContextUpdate::Section { source, key, text: None }
                if source == "skills" && key == "guidance"
        )));
        assert!(output.tools.unwrap().tools.is_empty());
    }

    #[tokio::test]
    async fn embedded_creator_is_disclosed_and_loads_without_a_source_directory() {
        let root = tempfile::tempdir().unwrap();
        let skills = Skill::discover_from(root.path(), None).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "skill-creator");
        assert!(matches!(skills[0].source, SkillSource::Embedded));
        let (context, tools) = prepared_skills(skills, None);
        let prompt = context
            .iter()
            .map(|update| update.model_input().text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(prompt.contains("`skill-creator`: Create or update an Ash skill"));
        assert!(!prompt.contains("# Create an Ash skill"));
        let output = tools
            .iter()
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
        assert!(
            matches!(output.effects.as_slice(), [ash_core::ToolEffect::SkillLoaded { tools, .. }] if tools.is_empty())
        );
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
            let skill = find_skill(&skills, "skill-creator").unwrap();
            let output = load_skill(skill, false).unwrap();
            assert!(output.contains(instructions));
            assert!(output.contains("Base directory for this skill:"));
            assert!(output.contains("<skill_files>"));
        }
    }

    #[test]
    fn skill_preparation_rejects_active_names_outside_the_discovered_catalog() {
        let skills = Skill::builtins().unwrap();
        assert!(
            matches!(Skill::prepare(skills, Some("missing")), Err(ToolError::Execution(error)) if error == "skill not found: missing")
        );
    }

    #[tokio::test]
    async fn prepared_skill_owns_context_without_repeating_active_body() {
        let skill = Skill {
            name: "example".into(),
            description: "example description".into(),
            tools: None,
            instructions: "specialized rules".into(),
            source: SkillSource::File(PathBuf::from("example.md")),
        };
        let (context, tools) = prepared_skills(vec![skill.clone()], None);
        assert!(context
            .iter()
            .any(|update| update.model_input().text().contains("example description")));
        assert!(context
            .iter()
            .all(|record| !record.text.contains("specialized rules")));
        assert_eq!(tools[0].name(), SKILL_TOOL_NAME);
        let (context, tools) = prepared_skills(vec![skill.clone()], Some(&skill.name));
        let prompt = context
            .iter()
            .map(|update| update.model_input().text())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(prompt.matches("specialized rules").count(), 1);
        let output = tools
            .first()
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
        let (context, tools) = prepared_skills(Vec::new(), None);
        assert!(tools.is_empty());
        assert!(context.iter().all(ash_core::ContextRecord::is_empty));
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

    #[cfg(unix)]
    #[test]
    fn discovery_reports_an_invalid_skills_directory_instead_of_treating_it_as_missing() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".agents"), "not a directory").unwrap();

        let error = Skill::discover_from(root.path(), None).unwrap_err();

        assert!(matches!(error, ash_core::AshError::Config(error)
            if error.to_string().contains(".agents/skills")));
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
        write_skill(&home_skills, "global-only", "global-only instructions");
        write_skill(
            &nested.join(".agents/skills"),
            "cwd-only",
            "cwd-only instructions",
        );
        write_skill(
            &nested.join("deeper/.agents/skills"),
            "deeper",
            "ignored deeper instructions",
        );

        let skills = Skill::discover_from(&nested, Some(&home_skills)).unwrap();

        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            vec!["cwd-only", "global-only", "review", "skill-creator"]
        );
        let skill = find_skill(&skills, "review").unwrap();
        let loaded = load_skill(skill, false).unwrap();
        assert!(loaded.contains("project review"));
        assert!(!loaded.contains("user review"));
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

        let skill = find_skill(&skills, "review").unwrap();
        let output = load_skill(skill, false).unwrap();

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

    #[tokio::test]
    async fn runtime_tool_uses_the_resolved_skill_for_body_and_tools() {
        let skill = Skill {
            name: "review".into(),
            description: "review code".into(),
            tools: Some(vec!["read".into(), "grep".into()]),
            instructions: "Review carefully.".into(),
            source: SkillSource::Embedded,
        };
        let (_, tools) = prepared_skills(vec![skill], None);
        let output = tools[0]
            .execute(
                ash_core::ToolContext {
                    session_id: ash_core::SessionId::new(),
                    message_id: ash_core::MessageId::new(),
                    part_id: ash_core::PartId::new(),
                    cancellation: ash_core::CancellationToken::new(),
                    deadline: None,
                },
                serde_json::json!({"name": "review"}),
            )
            .await
            .unwrap();

        assert!(output.text.contains("Review carefully."));
        let [ash_core::ToolEffect::SkillLoaded { name, tools }] = output.effects.as_slice() else {
            panic!("expected one skill-loaded effect");
        };
        assert_eq!(name, "review");
        assert_eq!(tools, &["read".to_string(), "grep".to_string()]);
    }

    #[test]
    fn skill_resource_paths_are_escaped_without_changing_markdown_instructions() {
        let root = tempfile::tempdir().unwrap();
        let skills_dir = root.path().join("skills & <metadata>");
        let directory = skills_dir.join("review");
        let body = "# Review\nPreserve <code> & Markdown.";
        write_skill(&skills_dir, "review", body);
        std::fs::write(directory.join("notes & <metadata>.md"), "notes").unwrap();
        let skills = Skill::load_from_dir(&skills_dir).unwrap();
        let skill = find_skill(&skills, "review").unwrap();
        let output = load_skill(skill, false).unwrap();
        assert!(output.contains(body));
        assert!(output.contains(&ash_core::escape_xml(&directory.to_string_lossy())));
        assert!(output.contains("notes &amp; &lt;metadata&gt;.md</file>"));
        assert!(!output.contains("skills & <metadata>"));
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

        let error = find_skill(&[skill], "missing").unwrap_err();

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
