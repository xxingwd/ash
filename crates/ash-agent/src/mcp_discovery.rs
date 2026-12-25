//! Stable model-facing entry points over the execution's selected MCP tools.
use std::sync::Arc;

use ash_core::{
    define_tool_with_options, CatalogEntry, Tool, ToolDefinition, ToolError, ToolOptions,
    ToolPreview,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(crate) const SEARCH: &str = "mcp_search";
pub(crate) const CALL: &str = "mcp_call";

const SEARCH_DESCRIPTION: &str = "Discover MCP tool schemas before calling mcp_call. Use an exact name from mcp_catalog or keywords. An empty query lists names and descriptions without schemas; use this if a keyword search finds nothing. Results have kind catalog or schemas and a tools array.";
const CALL_DESCRIPTION: &str = "Call an MCP tool using its exact name and arguments. First obtain its current parameters_schema with mcp_search. Only currently selected MCP tools are callable.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    /// Exact tool name from mcp_catalog, or keywords matching names and descriptions.
    /// Empty lists names and descriptions only. If no matches, use fewer terms or an exact name.
    query: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Call {
    /// Exact tool name returned by mcp_search.
    name: String,
    /// Arguments conforming to the tool's parameters_schema returned by mcp_search.
    arguments: serde_json::Map<String, serde_json::Value>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SearchResult {
    Catalog { tools: Vec<CatalogEntry> },
    Schemas { tools: Vec<ToolDefinition> },
}

fn search(tools: &[Arc<dyn Tool>], query: &str) -> SearchResult {
    let query = query.trim();
    if query.is_empty() {
        return SearchResult::Catalog {
            tools: tools
                .iter()
                .map(|tool| CatalogEntry {
                    name: tool.name().into(),
                    description: tool.description().chars().take(200).collect(),
                })
                .collect(),
        };
    }
    if let Some(tool) = tools.iter().find(|tool| tool.name() == query) {
        return SearchResult::Schemas {
            tools: vec![tool.definition()],
        };
    }
    let query = query.to_lowercase();
    SearchResult::Schemas {
        tools: tools
            .iter()
            .filter(|tool| {
                let text = format!("{} {}", tool.name(), tool.description()).to_lowercase();
                query.split_whitespace().all(|term| text.contains(term))
            })
            .map(|tool| tool.definition())
            .collect(),
    }
}

fn search_output(result: SearchResult) -> Result<String, ToolError> {
    let text =
        serde_json::to_string(&result).map_err(|error| ToolError::Execution(error.to_string()))?;
    if text.len() > crate::engine::MAX_AGENT_OUTPUT_BYTES {
        return Err(ToolError::Execution(
            "MCP search result exceeds the 64 KiB tool output limit. Use a more specific query or an exact tool name. An empty query lists names and descriptions without schemas. If one tool's schema exceeds the limit, reduce it on the MCP server.".into(),
        ));
    }
    Ok(text)
}

/// The live `mcp_search` executor over one execution's selected MCP tools.
///
/// # Errors
///
/// Returns [`ToolError`] if the fixed entry definition cannot be built.
pub(crate) fn search_tool(tools: Arc<[Arc<dyn Tool>]>) -> Result<Arc<dyn Tool>, ToolError> {
    define_tool_with_options(
        SEARCH,
        SEARCH_DESCRIPTION,
        ToolOptions::with_preview(|input| ToolPreview::fields(input, &["query"])),
        move |_, args: Search| {
            let tools = Arc::clone(&tools);
            async move { search_output(search(&tools, &args.query)) }
        },
    )
}

pub(crate) fn call_preview(input: &serde_json::Value) -> ToolPreview {
    ToolPreview::fields(input, &["name"])
}

/// The definition-only `mcp_call` envelope.
///
/// Calls are resolved to their selected target by [`resolve_call`] before
/// Runner applies that target's timeout and permit policies, so this entry has
/// no executor of its own.
///
/// # Errors
///
/// Returns [`ToolError`] if the fixed schema cannot be serialized.
pub(crate) fn call_definition() -> Result<ToolDefinition, ToolError> {
    let settings = schemars::generate::SchemaSettings::default().with(|settings| {
        settings.inline_subschemas = true;
        settings.meta_schema = None;
    });
    let schema = settings.into_generator().into_root_schema_for::<Call>();
    Ok(ToolDefinition {
        name: CALL.into(),
        description: CALL_DESCRIPTION.into(),
        output_schema: None,
        parameters_schema: serde_json::to_value(schema).map_err(|error| {
            ToolError::Execution(format!(
                "cannot serialize schema for tool '{CALL}': {error}"
            ))
        })?,
    })
}

/// Resolve an `mcp_call` envelope to its selected target and arguments.
///
/// # Errors
///
/// Returns [`ToolError`] for malformed envelopes or unselected tool names.
pub(crate) fn resolve_call<'a>(
    mut tools: impl Iterator<Item = &'a Arc<dyn Tool>>,
    arguments: serde_json::Value,
) -> Result<(&'a dyn Tool, serde_json::Value), ToolError> {
    let call: Call = serde_json::from_value(arguments)
        .map_err(|error| ToolError::Execution(format!("invalid args: {error}")))?;
    let tool = tools.find(|tool| tool.name() == call.name).ok_or_else(|| {
        ToolError::Execution(format!(
            "unavailable MCP tool: {}; use mcp_search to inspect current tools",
            call.name
        ))
    })?;
    Ok((tool.as_ref(), serde_json::Value::Object(call.arguments)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::define_tool;

    #[test]
    fn search_results_distinguish_catalogs_from_complete_schemas() {
        insta::assert_json_snapshot!(SearchResult::Catalog {
            tools: vec![CatalogEntry { name: "remote".into(), description: "Remote tool".into() }],
        }, @r#"
        {
          "kind": "catalog",
          "tools": [
            {
              "name": "remote",
              "description": "Remote tool"
            }
          ]
        }
        "#);
        insta::assert_json_snapshot!(SearchResult::Schemas {
            tools: vec![ToolDefinition {
                name: "remote".into(), description: "Remote tool".into(),
                output_schema: None,
                parameters_schema: serde_json::json!({"type":"object"}),
            }],
        }, @r#"
        {
          "kind": "schemas",
          "tools": [
            {
              "name": "remote",
              "description": "Remote tool",
              "parameters_schema": {
                "type": "object"
              }
            }
          ]
        }
        "#);
    }

    #[test]
    fn exact_search_preserves_case_and_takes_priority_over_keyword_matches() {
        let tools = ["mcp_test__echo", "mcp_test__Echo", "mcp_test__echo_extra"].map(|name| {
            define_tool(name, "Echo a response", |_, (): ()| async { Ok("ok") }).unwrap()
        });
        for name in ["mcp_test__echo", "mcp_test__Echo"] {
            let SearchResult::Schemas { tools: matches } = search(&tools, name) else {
                panic!("nonempty searches must return schemas");
            };
            assert_eq!(
                matches
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect::<Vec<_>>(),
                vec![name]
            );
        }
        let SearchResult::Schemas { tools: matches } = search(&tools, "MCP_TEST__ECHO") else {
            panic!("nonempty searches must return schemas");
        };
        assert_eq!(
            matches
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["mcp_test__echo", "mcp_test__Echo", "mcp_test__echo_extra"]
        );
    }

    #[test]
    fn keyword_search_ignores_case_and_requires_all_terms_across_name_and_description() {
        let tools = vec![
            define_tool(
                "mcp_test__Query",
                "List DATABASE tables",
                |_, (): ()| async { Ok("ok") },
            )
            .unwrap(),
            define_tool(
                "mcp_test__Other",
                "List database tables",
                |_, (): ()| async { Ok("ok") },
            )
            .unwrap(),
            define_tool("mcp_test__QueryOther", "List files", |_, (): ()| async {
                Ok("ok")
            })
            .unwrap(),
        ];
        let SearchResult::Schemas { tools: matches } = search(&tools, "  qUeRy\tDaTaBaSe  ") else {
            panic!("nonempty searches must return schemas");
        };
        assert_eq!(
            matches
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["mcp_test__Query"]
        );
    }

    #[test]
    fn oversized_search_returns_an_error_and_listing_stays_lightweight() {
        let tools = vec![
            define_tool("large", &"x".repeat(70 * 1024), |_, (): ()| async {
                Ok("ok")
            })
            .unwrap(),
        ];
        assert!(search_output(search(&tools, "large")).is_err());
        let listing = search_output(search(&tools, "")).unwrap();
        let listing: serde_json::Value = serde_json::from_str(&listing).unwrap();
        assert_eq!(listing["kind"], "catalog");
        assert_eq!(listing["tools"][0]["name"], "large");
        assert!(listing["tools"][0].get("parameters_schema").is_none());
    }

    #[test]
    fn call_definition_uses_the_same_schema_generator_as_function_tools() {
        let with_executor = define_tool(CALL, CALL_DESCRIPTION, |_, _: Call| async {
            Ok::<_, ToolError>(ash_core::ToolOutput::default())
        })
        .unwrap()
        .definition();
        assert_eq!(call_definition().unwrap(), with_executor);
    }

    #[test]
    fn resolve_call_selects_the_named_target_and_validates_the_envelope() {
        let tools = [define_tool("remote", "remote", |_, (): ()| async { Ok("ok") }).unwrap()];
        let (tool, arguments) = resolve_call(
            tools.iter(),
            serde_json::json!({"name": "remote", "arguments": {"value": 1}}),
        )
        .unwrap();
        assert_eq!(tool.name(), "remote");
        assert_eq!(arguments, serde_json::json!({"value": 1}));
        for arguments in [
            serde_json::json!({"name": "missing", "arguments": {}}),
            serde_json::json!({"name": "remote", "arguments": []}),
            serde_json::json!({"name": "remote", "arguments": {}, "extra": true}),
        ] {
            assert!(resolve_call(tools.iter(), arguments).is_err());
        }
    }
}
