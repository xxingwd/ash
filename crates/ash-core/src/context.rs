//! Structured external context. Historical values are immutable; a later value
//! replaces one complete category, including an explicit empty replacement.
use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{AshError, CancellationToken, Input, MessageId, SessionId, Tool};

/// Escape metadata placed inside prompt tags; Markdown instruction bodies stay verbatim.
pub fn escape_xml(value: &str) -> String {
    value
        .chars()
        .fold(String::with_capacity(value.len()), |mut text, ch| {
            match ch {
                '&' => text.push_str("&amp;"),
                '<' => text.push_str("&lt;"),
                '>' => text.push_str("&gt;"),
                '"' => text.push_str("&quot;"),
                '\'' => text.push_str("&apos;"),
                _ => text.push(ch),
            }
            text
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstructionFile {
    pub path: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveSkill {
    pub name: String,
    pub source: Option<String>,
    pub body: String,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerListing {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub tools: Vec<CatalogEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSummary {
    pub session_id: SessionId,
    pub parent_id: Option<SessionId>,
    pub name: String,
    pub running: bool,
    pub queued: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContextKind {
    Instructions,
    SkillCatalog,
    ActiveSkill,
    McpCatalog,
    Agents,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContextUpdate {
    Instructions { files: Vec<InstructionFile> },
    SkillCatalog { entries: Vec<SkillEntry> },
    ActiveSkill { skill: Option<ActiveSkill> },
    McpCatalog { servers: Vec<McpServerListing> },
    Agents { agents: Vec<AgentSummary> },
}

impl ContextUpdate {
    pub fn kind(&self) -> ContextKind {
        match self {
            Self::Instructions { .. } => ContextKind::Instructions,
            Self::SkillCatalog { .. } => ContextKind::SkillCatalog,
            Self::ActiveSkill { .. } => ContextKind::ActiveSkill,
            Self::McpCatalog { .. } => ContextKind::McpCatalog,
            Self::Agents { .. } => ContextKind::Agents,
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Instructions { files } => files.is_empty(),
            Self::SkillCatalog { entries } => entries.is_empty(),
            Self::ActiveSkill { skill } => skill.is_none(),
            Self::McpCatalog { servers } => servers.is_empty(),
            Self::Agents { agents } => agents.is_empty(),
        }
    }

    /// Shared model projection; providers only choose their wire representation.
    pub fn model_input(&self) -> Input {
        self.render_input("context_update", "This replaces all previous context of this category. An empty value revokes it. Historical tool results remain facts.")
    }

    pub fn baseline_input(&self) -> Input {
        self.render_input("context", "Initial context for this window. Later context updates replace the corresponding category.")
    }

    fn render_input(&self, tag: &str, description: &str) -> Input {
        let (kind, body) = match self {
            Self::Instructions { files } => {
                let body = files
                    .iter()
                    .map(|file| {
                        format!(
                            "Instructions from {}:\n{}",
                            escape_xml(&file.path),
                            file.body
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let body = if files.is_empty() {
                    body
                } else {
                    format!(
                        "These instructions apply to the current working environment. Global instructions appear first, followed by cwd instructions. When they conflict, cwd instructions take precedence. Direct user instructions take precedence over these files.\n\n{body}"
                    )
                };
                ("instructions", body)
            }
            Self::SkillCatalog { entries } => (
                "skill_catalog",
                entries
                    .iter()
                    .map(|entry| {
                        format!(
                            "- `{}`: {}",
                            escape_xml(&entry.name),
                            escape_xml(&entry.description)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Self::ActiveSkill { skill } => (
                "active_skill",
                skill
                    .as_ref()
                    .map(|skill| {
                        let source = skill
                            .source
                            .as_deref()
                            .map(|path| {
                                let directory = std::path::Path::new(path)
                                    .parent()
                                    .unwrap_or(std::path::Path::new("."));
                                format!(
                                    "Source: {}\nRelative paths in this skill resolve from {}.\n",
                                    escape_xml(path),
                                    escape_xml(&directory.to_string_lossy())
                                )
                            })
                            .unwrap_or_default();
                        format!(
                            "## Active skill: {}\n{}\n{}",
                            escape_xml(&skill.name),
                            source,
                            skill.body
                        )
                    })
                    .unwrap_or_default(),
            ),
            Self::McpCatalog { servers } => (
                "mcp_catalog",
                servers
                    .iter()
                    .map(|server| {
                        format!(
                            "{}: {}\n{}\n{}",
                            escape_xml(&server.name),
                            escape_xml(&server.description),
                            server.instructions,
                            server
                                .tools
                                .iter()
                                .map(|tool| format!(
                                    "- `{}`: {}",
                                    escape_xml(&tool.name),
                                    escape_xml(&tool.description)
                                ))
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            ),
            Self::Agents { agents } => (
                "agents",
                agents
                    .iter()
                    .map(|agent| {
                        format!(
                            "- {} ({}) parent={} running={} queued={}",
                            escape_xml(&agent.name),
                            agent.session_id,
                            agent
                                .parent_id
                                .map_or_else(|| "none".into(), |id| id.to_string()),
                            agent.running,
                            agent.queued
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        };
        Input::user(format!(
            "<{tag} kind=\"{kind}\">\n{description}\n{body}\n</{tag}>"
        ))
    }

    pub fn byte_len(&self) -> usize {
        self.model_input().byte_len()
    }

    pub fn normalize(&mut self) {
        match self {
            Self::Instructions { .. } => {} // Preserve global, then cwd order.
            Self::SkillCatalog { entries } => {
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                for entry in entries {
                    entry.tools.sort();
                    entry.tools.dedup();
                }
            }
            Self::ActiveSkill { skill } => {
                if let Some(skill) = skill {
                    skill.tools.sort();
                    skill.tools.dedup();
                }
            }
            Self::McpCatalog { servers } => {
                servers.sort_by(|a, b| a.name.cmp(&b.name));
                for server in servers {
                    server.tools.sort_by(|a, b| a.name.cmp(&b.name));
                }
            }
            Self::Agents { agents } => agents.sort_by_key(|agent| agent.session_id),
        }
    }
}

/// The latest value of each context category, derived from immutable updates.
/// This is an execution-local projection, not a second persistent log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveContext(BTreeMap<ContextKind, ContextUpdate>);

impl EffectiveContext {
    pub fn iter(&self) -> impl Iterator<Item = &ContextUpdate> {
        self.0.values()
    }

    pub fn into_updates(self) -> Vec<ContextUpdate> {
        self.0.into_values().collect()
    }

    pub fn updated(&self, updates: &[ContextUpdate]) -> Self {
        Self::from_iter(self.iter().chain(updates))
    }

    /// Missing categories retain their value; initial empty observations need no Part.
    pub fn pending(&self, candidates: &[ContextUpdate]) -> Vec<ContextUpdate> {
        candidates
            .iter()
            .filter(|candidate| match self.0.get(&candidate.kind()) {
                Some(previous) => previous != *candidate,
                None => !candidate.is_empty(),
            })
            .cloned()
            .collect()
    }

    pub fn skills(&self) -> &[SkillEntry] {
        match self.0.get(&ContextKind::SkillCatalog) {
            Some(ContextUpdate::SkillCatalog { entries }) => entries,
            _ => &[],
        }
    }

    pub fn active_skill(&self) -> Option<&ActiveSkill> {
        match self.0.get(&ContextKind::ActiveSkill) {
            Some(ContextUpdate::ActiveSkill { skill }) => skill.as_ref(),
            _ => None,
        }
    }
}

impl<'a> FromIterator<&'a ContextUpdate> for EffectiveContext {
    fn from_iter<T: IntoIterator<Item = &'a ContextUpdate>>(updates: T) -> Self {
        Self(
            updates
                .into_iter()
                .map(|update| (update.kind(), update.clone()))
                .collect(),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExtensionKind {
    Instructions,
    Skills,
    Mcp,
    Collaboration,
}

pub enum PrepareBoundary {
    Start,
    ModelRequest,
    ToolBatch,
}

pub struct PrepareContext<'a> {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub working_directory: &'a std::path::Path,
    pub cancellation: &'a CancellationToken,
    pub boundary: PrepareBoundary,
}

/// A source-specific snapshot. The variant restricts which categories and tools
/// can be contributed; `Unchanged` means no replacement, not an empty value.
#[derive(Default)]
pub enum PrepareOutput {
    #[default]
    Unchanged,
    Instructions {
        files: Vec<InstructionFile>,
    },
    Skills {
        catalog: Vec<SkillEntry>,
        active: Option<ActiveSkill>,
        tools: Option<Vec<Arc<dyn Tool>>>,
    },
    Mcp {
        servers: Vec<McpServerListing>,
        tools: Option<Vec<Arc<dyn Tool>>>,
    },
    Collaboration {
        agents: Vec<AgentSummary>,
        tools: Option<Vec<Arc<dyn Tool>>>,
    },
}

#[async_trait::async_trait]
pub trait Extension: Send + Sync {
    fn kind(&self) -> ExtensionKind;
    fn revision(&self) -> u64 {
        0
    }
    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput, AshError>;
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReplyMode {
    #[default]
    None,
    Sync,
    Async,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_metadata_cannot_close_context_tags_and_instruction_bodies_stay_verbatim() {
        let metadata = "<&\"'> </context_update>";
        let escaped = "&lt;&amp;&quot;&apos;&gt; &lt;/context_update&gt;";
        let body = "# Markdown\nUse <code> & preserve the original body.";
        let updates = [
            ContextUpdate::Instructions {
                files: vec![InstructionFile {
                    path: metadata.into(),
                    body: body.into(),
                }],
            },
            ContextUpdate::SkillCatalog {
                entries: vec![SkillEntry {
                    name: metadata.into(),
                    description: metadata.into(),
                    tools: vec![],
                }],
            },
            ContextUpdate::ActiveSkill {
                skill: Some(ActiveSkill {
                    name: metadata.into(),
                    source: Some(format!("/skills/{metadata}/SKILL.md")),
                    body: body.into(),
                    tools: vec![],
                }),
            },
            ContextUpdate::McpCatalog {
                servers: vec![McpServerListing {
                    name: metadata.into(),
                    description: metadata.into(),
                    instructions: body.into(),
                    tools: vec![CatalogEntry {
                        name: metadata.into(),
                        description: metadata.into(),
                    }],
                }],
            },
            ContextUpdate::Agents {
                agents: vec![AgentSummary {
                    session_id: SessionId::new(),
                    parent_id: None,
                    name: metadata.into(),
                    running: false,
                    queued: 0,
                }],
            },
        ];
        for update in &updates {
            let text = update.model_input().text();
            assert!(text.contains(escaped), "{text}");
            assert_eq!(text.matches("</context_update>").count(), 1);
            assert!(!text.contains(metadata));
        }
        for index in [0, 2, 3] {
            assert!(updates[index].model_input().text().contains(body));
        }
        let ContextUpdate::Instructions { files } = &updates[0] else {
            unreachable!()
        };
        assert_eq!(files[0].path, metadata);
    }

    #[test]
    fn instructions_preserve_source_order_and_explain_precedence() {
        let mut update = ContextUpdate::Instructions {
            files: vec![
                InstructionFile {
                    path: "/global/AGENTS.md".into(),
                    body: "global rule".into(),
                },
                InstructionFile {
                    path: "/cwd/AGENTS.md".into(),
                    body: "cwd rule".into(),
                },
            ],
        };
        update.normalize();
        let text = update.model_input().text();
        assert!(text.find("global rule").unwrap() < text.find("cwd rule").unwrap());
        assert!(text.contains("cwd instructions take precedence"));
        assert!(text.contains("Direct user instructions take precedence over these files"));
        assert!(!ContextUpdate::Instructions { files: vec![] }
            .model_input()
            .text()
            .contains("These instructions apply"));
    }

    #[test]
    fn omissions_preserve_values_and_explicit_empty_values_revoke_them() {
        let original = ContextUpdate::SkillCatalog {
            entries: vec![SkillEntry {
                name: "review".into(),
                description: "Review".into(),
                tools: vec![],
            }],
        };
        let empty = ContextUpdate::SkillCatalog { entries: vec![] };
        let initial = EffectiveContext::default();
        let confirmed = initial.updated(std::slice::from_ref(&original));
        assert!(initial.pending(std::slice::from_ref(&empty)).is_empty());
        assert!(confirmed.pending(&[]).is_empty());
        assert!(confirmed
            .pending(std::slice::from_ref(&original))
            .is_empty());
        assert_eq!(
            confirmed.pending(std::slice::from_ref(&empty)),
            vec![empty.clone()]
        );
        assert!(confirmed
            .skills()
            .iter()
            .any(|skill| skill.name == "review"));
        let revoked = confirmed.updated(std::slice::from_ref(&empty));
        assert!(revoked.skills().is_empty());
        assert_eq!(revoked.into_updates(), vec![empty.clone()]);
        assert_eq!(
            EffectiveContext::from_iter([&original, &empty]).into_updates(),
            vec![empty]
        );
    }

    #[test]
    fn inactive_skill_is_an_explicit_value() {
        let old = ContextUpdate::ActiveSkill { skill: None };
        insta::assert_json_snapshot!(old, @r#"
        {
          "kind": "active_skill",
          "skill": null
        }
        "#);
    }
}
