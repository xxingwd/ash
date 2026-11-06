use serde_json::Value;

/// Adapt canonical schemas at the provider boundary; execution keeps the original schema.
pub(crate) fn parameters(value: &Value) -> Value {
    let Ok(mut schema) = schemars::Schema::try_from(value.clone()) else {
        return value.clone();
    };
    normalize_tool_schema(&mut schema);
    schema.into()
}

/// Visit schema nodes only, preserving argument names and example/default data.
fn normalize_tool_schema(schema: &mut schemars::Schema) {
    schemars::transform::transform_subschemas(&mut normalize_tool_schema, schema);
    schema.remove("$schema");
    schema.remove("title");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_adaptation_does_not_change_the_canonical_definition() {
        let original = serde_json::json!({"title":"Args", "type":"object", "properties": {"limit":{"type":["integer","null"]}}});
        let adapted = parameters(&original);
        assert_eq!(
            original["properties"]["limit"]["type"],
            serde_json::json!(["integer", "null"])
        );
        assert_eq!(
            adapted["properties"]["limit"]["type"],
            serde_json::json!(["integer", "null"])
        );
        assert!(adapted.get("title").is_none());
    }

    #[test]
    fn normalizes_schema_nodes_but_preserves_nullable_unions_and_literal_data() {
        let mut schema = schemars::json_schema!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Args",
            "type": "object",
            "properties": {
                "title": {"type": "string", "title": "Title argument"},
                "optional": {"type": ["null", "string"], "description": "directory"},
                "required_nullable": {"type": ["integer", "null"]},
                "union": {"type": ["string", "number", "null"]},
                "only_null": {"type": "null"},
                "entries": {"type": "array", "items": {
                    "type": "object", "title": "Entry",
                    "properties": {"flag": {"type": ["boolean", "null"]}}
                }}
            },
            "required": ["required_nullable"],
            "$defs": {"Nested": {"type": "object", "title": "Nested", "properties": {
                "count": {"type": ["integer", "null"]}
            }}},
            "default": {"title": "literal", "$schema": "literal", "properties": {
                "literal": {"type": ["string", "null"]}
            }},
            "examples": [{"title": "literal", "$schema": "literal"}]
        });
        let original = schema.as_value().clone();
        normalize_tool_schema(&mut schema);
        let schema = schema.as_value();
        assert!(schema.get("$schema").is_none());
        assert!(schema.get("title").is_none());
        assert_eq!(
            schema["properties"]["title"],
            serde_json::json!({"type": "string"})
        );
        assert!(schema["properties"]["entries"]["items"]
            .get("title")
            .is_none());
        assert!(schema["$defs"]["Nested"].get("title").is_none());
        assert_eq!(
            schema["properties"]["optional"]["type"],
            serde_json::json!(["null", "string"])
        );
        assert_eq!(schema["properties"]["optional"]["description"], "directory");
        assert_eq!(
            schema["properties"]["entries"]["items"]["properties"]["flag"]["type"],
            serde_json::json!(["boolean", "null"])
        );
        assert_eq!(
            schema["$defs"]["Nested"]["properties"]["count"]["type"],
            serde_json::json!(["integer", "null"])
        );
        for name in ["required_nullable", "union", "only_null"] {
            assert_eq!(schema["properties"][name], original["properties"][name]);
        }
        assert_eq!(schema["default"], original["default"]);
        assert_eq!(schema["examples"], original["examples"]);
    }
}
