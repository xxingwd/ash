use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use crate::scrollback::{sanitize_single_line, sanitize_terminal_text};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolRenderer {
    Bash,
    Edit,
    Write,
    Generic(OutputPresentation),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputPresentation {
    Omitted,
    Expandable,
    Summary,
    Preview,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolGrouping {
    Never,
    Always,
    Collapsed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToolDisplay {
    pub renderer: ToolRenderer,
    pub grouping: ToolGrouping,
}

impl ToolDisplay {
    const fn generic(output: OutputPresentation, grouping: ToolGrouping) -> Self {
        Self {
            renderer: ToolRenderer::Generic(output),
            grouping,
        }
    }
}

const GENERIC_PREVIEW: ToolDisplay =
    ToolDisplay::generic(OutputPresentation::Preview, ToolGrouping::Never);
const GENERIC_SUMMARY: ToolDisplay =
    ToolDisplay::generic(OutputPresentation::Summary, ToolGrouping::Never);
const GENERIC_EXPANDABLE: ToolDisplay =
    ToolDisplay::generic(OutputPresentation::Expandable, ToolGrouping::Collapsed);

struct ToolSpec {
    display: ToolDisplay,
    detail: fn(&Value) -> String,
}

impl ToolSpec {
    const fn new(display: ToolDisplay, detail: fn(&Value) -> String) -> Self {
        Self { display, detail }
    }
}

fn tool_spec(name: &str) -> ToolSpec {
    let standalone = |renderer| ToolDisplay {
        renderer,
        grouping: ToolGrouping::Never,
    };
    match name {
        "bash" => ToolSpec::new(standalone(ToolRenderer::Bash), |args| {
            string_argument(args, "command")
        }),
        "edit" => ToolSpec::new(standalone(ToolRenderer::Edit), raw_path_argument),
        "write" => ToolSpec::new(standalone(ToolRenderer::Write), raw_path_argument),
        "read" => ToolSpec::new(
            ToolDisplay::generic(OutputPresentation::Omitted, ToolGrouping::Always),
            short_path_argument,
        ),
        "glob" | "grep" => ToolSpec::new(GENERIC_SUMMARY, |args| string_argument(args, "pattern")),
        "webfetch" => ToolSpec::new(GENERIC_SUMMARY, url_argument),
        "skill" => ToolSpec::new(GENERIC_EXPANDABLE, |args| string_argument(args, "name")),
        "agent" => ToolSpec::new(GENERIC_EXPANDABLE, |args| {
            args.get("profile")
                .map_or_else(|| "default".into(), |_| string_argument(args, "profile"))
        }),
        "agent_status" | "list" => ToolSpec::new(GENERIC_SUMMARY, |args| {
            args.get("agent")
                .and_then(Value::as_str)
                .map_or_else(|| "all agents".into(), sanitize_single_line)
        }),
        "wait" | "wait_agent" | "message" | "remove" => {
            ToolSpec::new(GENERIC_EXPANDABLE, |args| string_argument(args, "agent"))
        }
        _ => ToolSpec::new(GENERIC_PREVIEW, |_| String::new()),
    }
}

pub fn tool_display_for(name: &str) -> ToolDisplay {
    tool_spec(name).display
}

pub fn tool_display_for_result(name: &str, is_error: bool) -> ToolDisplay {
    let display = tool_display_for(name);
    // Failed Bash commands retain the highlighted command line.
    if is_error && display.renderer != ToolRenderer::Bash {
        GENERIC_PREVIEW
    } else {
        display
    }
}

/// One tool call's title label and detail. The label is the exact tool
/// name; presentation (label casing, state colors) happens at the render
/// layer.
pub fn tool_call_summary(name: &str, arguments: &Value) -> (String, String) {
    (
        if matches!(name, "agent_status" | "list") {
            "Agent status".into()
        } else {
            name.to_string()
        },
        (tool_spec(name).detail)(arguments),
    )
}

/// Consecutive same-name tools join a group only when this tool's display
/// policy says so. Failed tools never group, regardless of this setting.
pub fn is_groupable_tool(name: &str, expanded: bool) -> bool {
    match tool_display_for(name).grouping {
        ToolGrouping::Always => true,
        ToolGrouping::Collapsed => !expanded,
        ToolGrouping::Never => false,
    }
}

pub fn grouped_tool_summary(name: &str, details: &[String]) -> (String, String) {
    let mut seen = HashSet::new();
    let unique = details
        .iter()
        .filter_map(|detail| (!detail.is_empty()).then_some(detail.as_str()))
        .filter(|detail| seen.insert(*detail))
        .collect::<Vec<_>>();
    (name.to_string(), unique.join(", "))
}

fn raw_path_argument(arguments: &Value) -> String {
    arguments
        .get("path")
        .and_then(Value::as_str)
        .map(sanitize_single_line)
        .unwrap_or_default()
}

/// Drop the workspace prefix when `path` is inside `working_dir`. Paths outside
/// the workspace stay absolute. Matching is on path components, so
/// `/tmp/workspace-other` is not treated as inside `/tmp/workspace`.
pub fn workspace_path(path: &str, working_dir: &Path) -> String {
    let normalized = sanitize_single_line(path);
    Path::new(&normalized)
        .strip_prefix(working_dir)
        .ok()
        .map(|relative| {
            if relative.as_os_str().is_empty() {
                ".".to_string()
            } else {
                relative.to_string_lossy().replace('\\', "/")
            }
        })
        .unwrap_or_else(|| normalized.replace('\\', "/"))
}

fn short_path_argument(arguments: &Value) -> String {
    arguments
        .get("path")
        .and_then(Value::as_str)
        .map(display_path)
        .unwrap_or_default()
}

fn string_argument(arguments: &Value, key: &str) -> String {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(collapse_whitespace)
        .unwrap_or_default()
}

fn url_argument(arguments: &Value) -> String {
    let url = string_argument(arguments, "url");
    let without_fragment = url.split_once('#').map_or(url.as_str(), |(head, _)| head);
    let without_query = without_fragment
        .split_once('?')
        .map_or(without_fragment, |(head, _)| head);
    let Some((scheme, rest)) = without_query.split_once("://") else {
        return without_query.to_string();
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    format!("{scheme}://{host}{path}")
}

pub(crate) fn display_path(path: &str) -> String {
    let normalized = sanitize_single_line(path).replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    trimmed
        .split('/')
        .rev()
        .find(|part| !part.is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Collapse runs of whitespace to single spaces (unlike
/// `scrollback::sanitize_single_line`, which only replaces newlines).
fn collapse_whitespace(value: &str) -> String {
    sanitize_terminal_text(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Presentation-only projection; malformed results fall back to a visible preview.
pub(crate) fn agent_status_summary(output: &str) -> Option<String> {
    let value: Value = serde_json::from_str(output).ok()?;
    let (mut summary, agents) = if let Some(agents) = value.get("agents") {
        let agents = agents.as_array()?;
        let summary = match agents.len() {
            0 => "No agents".into(),
            1 => "1 agent".into(),
            count => format!("{count} agents"),
        };
        (summary, agents.as_slice())
    } else {
        (
            value.get("state")?.as_str()?.to_owned(),
            std::slice::from_ref(&value),
        )
    };
    let queued = agents
        .iter()
        .filter_map(|agent| agent.get("reports_queued").and_then(Value::as_u64))
        .sum::<u64>();
    if queued > 0 {
        summary.push_str(&format!(" · {queued} reports queued in parent"));
    }
    if agents
        .iter()
        .any(|agent| agent.get("processing_report").and_then(Value::as_bool) == Some(true))
    {
        summary.push_str(" · parent processing report");
    }
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_summary_distinguishes_parent_backlog_and_invalid_output() {
        assert_eq!(
            agent_status_summary(r#"{"agents":[]}"#).as_deref(),
            Some("No agents")
        );
        assert_eq!(
            agent_status_summary(r#"{"agents":[{"state":"idle","reports_queued":2}]}"#).as_deref(),
            Some("1 agent · 2 reports queued in parent")
        );
        assert_eq!(
            agent_status_summary(r#"{"state":"idle","processing_report":true}"#).as_deref(),
            Some("idle · parent processing report")
        );
        assert_eq!(
            agent_status_summary(r#"{"state":"idle","pending_results":1}"#).as_deref(),
            Some("idle")
        );
        assert!(agent_status_summary("malformed").is_none());
        assert!(agent_status_summary(r#"{"agents":null}"#).is_none());
        assert_eq!(
            tool_call_summary("agent_status", &json!({})),
            ("Agent status".into(), "all agents".into())
        );
    }

    #[test]
    fn labels_tools_by_name_with_argument_details() {
        assert_eq!(
            tool_call_summary("bash", &json!({"command": "cargo test"})),
            ("bash".to_string(), "cargo test".to_string())
        );
        assert_eq!(
            tool_call_summary(
                "bash",
                &json!({"command": "rg reasoning /work/ash/crates/ash-tui/src"}),
            ),
            (
                "bash".to_string(),
                "rg reasoning /work/ash/crates/ash-tui/src".to_string()
            )
        );
        assert_eq!(
            tool_call_summary(
                "webfetch",
                &json!({"url": "https://user:secret@example.com/docs?q=token#section"}),
            ),
            (
                "webfetch".to_string(),
                "https://example.com/docs".to_string()
            )
        );
        assert_eq!(
            tool_call_summary("glob", &json!({"pattern": "**/*.rs"})),
            ("glob".to_string(), "**/*.rs".to_string())
        );
        assert_eq!(
            tool_call_summary("grep", &json!({"pattern": "TODO|FIXME"})),
            ("grep".to_string(), "TODO|FIXME".to_string())
        );
        assert_eq!(
            tool_call_summary("skill", &json!({"name": "review"})),
            ("skill".to_string(), "review".to_string())
        );
    }

    #[test]
    fn collaboration_tool_names_read_as_labels() {
        assert_eq!(
            tool_call_summary("message", &json!({"agent": "Aaliyah", "message": "hi"}),),
            ("message".to_string(), "Aaliyah".to_string())
        );
        assert_eq!(
            tool_call_summary("agent", &json!({"profile": "review"})),
            ("agent".to_string(), "review".to_string())
        );
        assert_eq!(
            tool_call_summary("agent", &json!({})),
            ("agent".into(), "default".into())
        );
        assert_eq!(
            tool_call_summary("message", &json!({"agent":"Aaliyah"})),
            ("message".into(), "Aaliyah".into())
        );
        assert_eq!(
            grouped_tool_summary(
                "message",
                &["Aaliyah".into(), "Aaron".into(), "Aaliyah".into()]
            ),
            ("message".into(), "Aaliyah, Aaron".into())
        );
        for name in ["message", "remove"] {
            assert_eq!(
                tool_call_summary(name, &json!({"agent":"Aaron"})),
                (name.into(), "Aaron".into())
            );
        }
        assert_eq!(
            tool_call_summary("custom_tool", &json!({"payload": "x"})),
            ("custom_tool".to_string(), String::new())
        );
    }

    #[test]
    fn preserves_edit_and_write_paths_but_shortens_reads() {
        let edit = tool_call_summary(
            "edit",
            &json!({
                "path": "/home/user/work/ash/crates/ash-tui/src/inline.rs",
                "old": "many lines of old content",
                "new": "many lines of new content"
            }),
        );
        let write = tool_call_summary(
            "write",
            &json!({"path": "crates/ash-tui/src/new.rs", "content": "content"}),
        );
        let read = tool_call_summary(
            "read",
            &json!({"path": "/home/user/work/ash/crates/ash-tui/src/inline.rs"}),
        );

        assert_eq!(
            edit,
            (
                "edit".to_string(),
                "/home/user/work/ash/crates/ash-tui/src/inline.rs".to_string()
            )
        );
        assert_eq!(
            write,
            ("write".to_string(), "crates/ash-tui/src/new.rs".to_string())
        );
        assert_eq!(read, ("read".to_string(), "inline.rs".to_string()));
    }

    #[test]
    fn groups_matching_tools_behind_one_action() {
        assert_eq!(
            grouped_tool_summary(
                "read",
                &["inline.rs".to_string(), "viewport.rs".to_string()],
            ),
            ("read".to_string(), "inline.rs, viewport.rs".to_string())
        );
        assert_eq!(
            grouped_tool_summary("skill", &["review".to_string(), "explore".to_string()]),
            ("skill".to_string(), "review, explore".to_string())
        );
    }

    #[test]
    fn group_summaries_keep_every_unique_detail() {
        let details = ["a", "b", "c", "d", "e", "f"].map(str::to_string);

        assert_eq!(
            grouped_tool_summary("read", &details),
            ("read".to_string(), "a, b, c, d, e, f".to_string())
        );
    }

    #[test]
    fn group_summaries_deduplicate_details() {
        assert_eq!(
            grouped_tool_summary("read", &["app.rs".to_string(), "app.rs".to_string()]),
            ("read".to_string(), "app.rs".to_string())
        );
    }

    #[test]
    fn display_policy_is_centralized_by_tool_kind() {
        assert_eq!(
            tool_display_for("bash"),
            ToolDisplay {
                renderer: ToolRenderer::Bash,
                grouping: ToolGrouping::Never,
            }
        );
        assert_eq!(
            tool_display_for("edit"),
            ToolDisplay {
                renderer: ToolRenderer::Edit,
                grouping: ToolGrouping::Never,
            }
        );
        assert_eq!(
            tool_display_for("write"),
            ToolDisplay {
                renderer: ToolRenderer::Write,
                grouping: ToolGrouping::Never,
            }
        );
        assert_eq!(
            tool_display_for("read"),
            ToolDisplay::generic(OutputPresentation::Omitted, ToolGrouping::Always)
        );
        for name in ["grep", "glob", "webfetch", "list", "agent_status"] {
            assert_eq!(tool_display_for(name), GENERIC_SUMMARY, "{name}");
        }
        for name in ["skill", "agent", "message", "remove"] {
            assert_eq!(tool_display_for(name), GENERIC_EXPANDABLE, "{name}");
        }
        assert_eq!(tool_display_for("custom_tool"), GENERIC_PREVIEW);
        assert_eq!(tool_display_for_result("read", true), GENERIC_PREVIEW);
        assert_eq!(tool_display_for_result("message", true), GENERIC_PREVIEW);
        assert_eq!(
            tool_display_for_result("bash", true),
            tool_display_for("bash")
        );
    }

    #[test]
    fn workspace_path_strips_the_working_directory_prefix() {
        use std::path::Path;
        let root = Path::new("/home/user/workspace/project");
        assert_eq!(
            workspace_path("/home/user/workspace/project/docs/design.md", root,),
            "docs/design.md"
        );
        assert_eq!(workspace_path("/etc/hosts", root), "/etc/hosts");
        assert_eq!(
            workspace_path("/home/user/workspace/other/file.rs", root),
            "/home/user/workspace/other/file.rs"
        );
        assert_eq!(workspace_path("docs/local.md", root), "docs/local.md");
        assert_eq!(workspace_path(root.to_str().unwrap(), root), ".");
    }
}
