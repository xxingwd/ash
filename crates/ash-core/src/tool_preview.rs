//! Bounded facts for displaying a call without loading its arguments or output.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPreview {
    pub description: String,
    pub resource: Option<ToolResource>,
    pub changes: Option<LineChanges>,
    pub waiting_for_agent: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResource {
    File {
        path: String,
        line: Option<u64>,
        limit: Option<u64>,
        read: bool,
    },
    Edit {
        path: String,
    },
    Url {
        url: String,
    },
    Session {
        session_id: crate::SessionId,
    },
}
impl ToolResource {
    pub fn target_bytes(&self) -> usize {
        match self {
            Self::File { path, .. } | Self::Edit { path } => path.len(),
            Self::Url { url } => url.len(),
            Self::Session { .. } => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineChanges {
    pub additions: u64,
    pub deletions: u64,
}
impl ToolPreview {
    pub fn bounded(mut self) -> Self {
        self.description = self.description.chars().take(160).collect();
        let target = match &self.resource {
            Some(ToolResource::File { path, .. } | ToolResource::Edit { path }) => Some(path),
            Some(ToolResource::Url { url }) => Some(url),
            _ => None,
        };
        if target.is_some_and(|target| target.len() > 4096) {
            self.resource = None;
        }
        self
    }
    pub fn byte_len(&self) -> usize {
        self.description.len()
            + match &self.resource {
                Some(ToolResource::File { path, .. } | ToolResource::Edit { path }) => path.len(),
                Some(ToolResource::Url { url }) => url.len(),
                _ => 0,
            }
    }
    pub fn generic(arguments: &Value) -> Self {
        let description = arguments
            .as_object()
            .into_iter()
            .flat_map(|args| args.iter())
            .take(8)
            .map(|(key, value)| {
                let value = match value {
                    Value::String(text) => text.chars().take(160).collect(),
                    Value::Array(items) => format!("[{} 项]", items.len()),
                    Value::Object(_) => "{…}".into(),
                    value => value.to_string(),
                };
                format!("{}: {value}", key.chars().take(160).collect::<String>())
            })
            .collect::<Vec<_>>()
            .join(" · ");
        Self {
            description: description.chars().take(160).collect(),
            ..Self::default()
        }
    }
    pub fn text(text: &str) -> Self {
        Self {
            description: text.chars().take(160).collect(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_generic_strings_keys_and_nested_data_without_serializing_them() {
        let input = serde_json::json!({"command":"中".repeat(1_000_000),"edits":[{"huge":"x".repeat(1_000_000)}]});
        let preview = ToolPreview::generic(&input);
        assert!(preview.description.chars().count() <= 160);
        assert!(serde_json::to_string(&preview).unwrap().len() < 1024);
        assert!(preview.resource.is_none());
        let preview = ToolPreview {
            description: "a".repeat(1000),
            resource: Some(ToolResource::Edit {
                path: "x".repeat(10000),
            }),
            ..Default::default()
        }
        .bounded();
        assert_eq!(preview.description.len(), 160);
        assert!(preview.resource.is_none());
    }
}
