mod bash;
mod edit;
mod glob;
mod grep;
mod image;
mod path;
mod read;
mod timeout;
mod truncate;
mod webfetch;
mod write;

use ash_core::{Tool, ToolError};
use std::{path::PathBuf, sync::Arc};

use crate::path::Workspace;

pub use path::{open_regular, read_limited, resolve_working_directory};

/// Build the default tool set for the given working directory.
///
/// # Errors
///
/// Returns `ToolError` when the working directory or a built-in tool is invalid.
pub fn tools(working_dir: impl Into<PathBuf>) -> Result<Vec<Arc<dyn Tool>>, ToolError> {
    let workspace = Workspace::new(working_dir.into())?;
    Ok(vec![
        read::tool(Arc::clone(&workspace))?,
        glob::tool(Arc::clone(&workspace))?,
        grep::tool(Arc::clone(&workspace))?,
        bash::tool(Arc::clone(&workspace))?,
        edit::tool(Arc::clone(&workspace))?,
        write::tool(Arc::clone(&workspace))?,
        webfetch::tool()?,
    ])
}

fn search_preview(input: &serde_json::Value, include: Option<&str>) -> ash_core::ToolPreview {
    let path = input["path"].as_str().filter(|path| *path != ".");
    ash_core::ToolPreview::join(
        [input["pattern"].as_str(), path, include]
            .into_iter()
            .flatten(),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn exposes_the_supported_tools_by_default() {
        let names = tools(".")
            .unwrap()
            .into_iter()
            .map(|tool| tool.name().to_string())
            .collect::<Vec<_>>();

        assert_eq!(
            names,
            ["read", "glob", "grep", "bash", "edit", "write", "webfetch"]
        );
    }

    #[test]
    fn previews_show_the_requested_work_without_file_contents_or_execution_options() {
        use serde_json::json;
        let tools = tools(".").unwrap();
        for (name, input, expected) in [
            (
                "read",
                json!({"path":"a.rs","offset":8,"limit":3}),
                "a.rs:8–10",
            ),
            ("read", json!({"path":"a.rs","offset":8}), "a.rs:8"),
            ("read", json!({"path":"a.rs","limit":3}), "a.rs:1–3"),
            ("write", json!({"path":"a.rs","content":"private"}), "a.rs"),
            (
                "edit",
                json!({"path":"a.rs","edits":[{"oldText":"old","newText":"new"}]}),
                "a.rs",
            ),
            ("glob", json!({"pattern":"*.rs","path":"src"}), "*.rs · src"),
            (
                "grep",
                json!({"pattern":".","path":".","include":"*.rs"}),
                ". · *.rs",
            ),
            (
                "bash",
                json!({"command":"cargo test","cwd":"/tmp","timeout":9}),
                "cargo test",
            ),
            (
                "webfetch",
                json!({"url":"https://example.org","timeout":8}),
                "https://example.org",
            ),
        ] {
            let tool = tools.iter().find(|tool| tool.name() == name).unwrap();
            assert_eq!(tool.preview(&input).summary(), expected, "{name}");
        }
    }

    #[test]
    fn builtin_schemas_expose_only_the_supported_arguments() {
        let definitions = tools(".")
            .unwrap()
            .into_iter()
            .map(|tool| (tool.name().to_string(), tool.definition()))
            .collect::<BTreeMap<_, _>>();

        assert_eq!(
            property_names(&definitions["read"]),
            ["limit", "offset", "path"]
        );
        assert_eq!(property_names(&definitions["glob"]), ["path", "pattern"]);
        assert_eq!(
            property_names(&definitions["grep"]),
            ["include", "path", "pattern"]
        );
        assert_eq!(
            property_names(&definitions["bash"]),
            ["command", "cwd", "timeout"]
        );
        assert_eq!(property_names(&definitions["edit"]), ["edits", "path"]);
        assert_eq!(property_names(&definitions["write"]), ["content", "path"]);
        assert_eq!(property_names(&definitions["webfetch"]), ["timeout", "url"]);
        assert_eq!(required_names(&definitions["read"]), ["path"]);
        assert_eq!(required_names(&definitions["glob"]), ["pattern"]);
        assert_eq!(required_names(&definitions["grep"]), ["pattern"]);
        assert_eq!(required_names(&definitions["bash"]), ["command"]);
        assert_eq!(required_names(&definitions["edit"]), ["edits", "path"]);
        assert_eq!(required_names(&definitions["write"]), ["content", "path"]);
        assert_eq!(required_names(&definitions["webfetch"]), ["url"]);

        assert_eq!(
            definitions["read"].parameters_schema["properties"]["path"]["description"],
            "File path, relative to the current directory or absolute"
        );
        assert_eq!(
            definitions["write"].parameters_schema["properties"]["path"]["description"],
            "File path, relative to the current directory or absolute"
        );
        assert_eq!(
            definitions["edit"].parameters_schema["properties"]["path"]["description"],
            "File path, relative to the current directory or absolute"
        );
        assert_eq!(
            definitions["glob"].parameters_schema["properties"]["path"]["description"],
            "Directory to search. Defaults to the current directory."
        );
        assert_eq!(
            definitions["grep"].parameters_schema["properties"]["path"]["description"],
            "File or directory to search. Defaults to the current directory."
        );
        assert_eq!(
            definitions["bash"].parameters_schema["properties"]["cwd"]["description"],
            "Directory to run in. Defaults to the current directory."
        );
        assert!(definitions["bash"]
            .description
            .contains("Each call starts in the current directory."));
        assert!(!definitions["bash"].description.contains("`cd`"));

        let edit_schema = &definitions["edit"].parameters_schema;
        assert!(edit_schema.get("$defs").is_none());
        assert!(edit_schema.get("$schema").is_none());
        assert_eq!(edit_schema["title"], "EditArgs");
        assert_eq!(edit_schema["properties"]["edits"]["type"], "array");
        let edit_items = &edit_schema["properties"]["edits"]["items"];
        assert!(edit_items.get("$ref").is_none());
        assert_eq!(edit_items["type"], "object");
        assert_eq!(
            edit_items["required"],
            serde_json::json!(["oldText", "newText"])
        );
        let mut replacement_properties = edit_items["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        replacement_properties.sort_unstable();
        assert_eq!(replacement_properties, ["newText", "oldText"]);
    }

    fn property_names(definition: &ash_core::ToolDefinition) -> Vec<&str> {
        let mut names = definition.parameters_schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    }

    fn required_names(definition: &ash_core::ToolDefinition) -> Vec<&str> {
        let mut names = definition.parameters_schema["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    }
}
