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

fn search_preview(input: &serde_json::Value) -> ash_core::ToolPreview {
    let description = ["pattern", "path", "include"]
        .into_iter()
        .filter_map(|key| input[key].as_str())
        .filter(|text| !text.is_empty() && *text != ".")
        .map(|text| text.chars().take(160).collect::<String>())
        .collect::<Vec<_>>()
        .join(" · ");
    ash_core::ToolPreview::text(&description)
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
