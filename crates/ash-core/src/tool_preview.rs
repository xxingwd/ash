//! Bounded facts for displaying a call without loading its arguments or output.
use serde::{Deserialize, Serialize};
use serde_json::Value;

const PREVIEW_CHARS: usize = 160;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolPreview {
    pub description: String,
    pub resource: Option<ToolResource>,
    pub changes: Option<LineChanges>,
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
    /// Keep the range or change count intact even when the path is long.
    pub fn with_suffix(text: &str, suffix: &str) -> String {
        let space = PREVIEW_CHARS.saturating_sub(suffix.chars().count());
        if space == 0 {
            return suffix.chars().take(PREVIEW_CHARS).collect();
        }
        let mut prefix: String = text.chars().take(space).collect();
        if prefix.len() < text.len() {
            prefix.pop();
            prefix.push('…');
        }
        prefix.push_str(suffix);
        prefix
    }

    pub fn summary(&self) -> String {
        let Some(changes) = self.changes else {
            return self.description.clone();
        };
        let counts = format!("+{} −{}", changes.additions, changes.deletions);
        if self.description.is_empty() {
            return counts;
        }
        Self::with_suffix(&self.description, &format!(" · {counts}"))
    }

    pub fn bounded(mut self) -> Self {
        self.description = self.description.chars().take(PREVIEW_CHARS).collect();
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
    /// Show only the selected text arguments, in the order chosen by the tool.
    pub fn fields(input: &Value, keys: &[&str]) -> Self {
        let values = keys.iter().filter_map(|key| input[*key].as_str());
        Self::join(values)
    }

    pub fn join<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut description = String::new();
        for value in values.into_iter().filter(|value| !value.is_empty()) {
            if !description.is_empty() {
                description.push_str(" · ");
            }
            description.extend(value.chars().take(PREVIEW_CHARS));
        }
        Self::text(&description)
    }

    pub fn generic(arguments: &Value) -> Self {
        let description = arguments
            .as_object()
            .into_iter()
            .flat_map(|args| args.iter())
            .take(8)
            .map(|(key, value)| {
                let value = match value {
                    Value::String(text) => text.chars().take(PREVIEW_CHARS).collect(),
                    Value::Array(items) => format!("[{} 项]", items.len()),
                    Value::Object(_) => "{…}".into(),
                    value => value.to_string(),
                };
                format!(
                    "{}: {value}",
                    key.chars().take(PREVIEW_CHARS).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join(" · ");
        Self::text(&description)
    }
    pub fn text(text: &str) -> Self {
        Self {
            description: text.chars().take(PREVIEW_CHARS).collect(),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_file_previews_retain_the_complete_change_count() {
        let mut preview = ToolPreview::text(&"文".repeat(200));
        preview.changes = Some(LineChanges {
            additions: 12,
            deletions: 2,
        });
        let summary = preview.summary();
        assert_eq!(summary.chars().count(), PREVIEW_CHARS);
        assert!(summary.ends_with("… · +12 −2"));
    }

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
