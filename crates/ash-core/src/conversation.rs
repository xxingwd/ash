use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{Content, ToolCallId, ToolOutput};

pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub content: Vec<Content>,
}

impl Input {
    pub fn validate(&self) -> Result<(), crate::AshError> {
        if self.is_empty() {
            return Err(crate::AshError::Config("input must not be empty".into()));
        }
        if self.byte_len() > MAX_INPUT_BYTES {
            return Err(crate::AppError::PayloadTooLarge.into());
        }
        for content in &self.content {
            if let Content::Image { media_type, data } = content {
                if !matches!(
                    media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                ) {
                    return Err(crate::AshError::Config(format!(
                        "unsupported image media type: {media_type}"
                    )));
                }
                if data.is_empty() {
                    return Err(crate::AshError::Config("image must not be empty".into()));
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            content: vec![Content::Text(text.into())],
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
            || self.content.iter().all(|content| match content {
                Content::Text(text) => text.trim().is_empty(),
                Content::Image { data, .. } => data.is_empty(),
            })
    }

    /// Approximate owned payload bytes without serializing image bytes as JSON integers.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.content
            .iter()
            .map(Content::byte_len)
            .fold(0usize, usize::saturating_add)
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .map(Content::display_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Same text as [`Self::text`], moving the only text segment instead of cloning it.
    #[must_use]
    pub fn into_text(self) -> String {
        let mut contents = self.content.into_iter();
        let Some(first) = contents.next() else {
            return String::new();
        };
        let Some(second) = contents.next() else {
            return match first {
                Content::Text(text) => text,
                Content::Image { media_type, .. } => format!("[image: {media_type}]"),
            };
        };
        let mut text = first.display_text();
        text.push('\n');
        text.push_str(&second.display_text());
        for content in contents {
            text.push('\n');
            text.push_str(&content.display_text());
        }
        text
    }

    /// First non-blank text, without surrounding whitespace. Internal newlines stay.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.content.iter().find_map(|content| match content {
            Content::Text(text) => {
                let trimmed = text.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            Content::Image { .. } => None,
        })
    }
}

impl From<String> for Input {
    fn from(value: String) -> Self {
        Self::user(value)
    }
}

impl From<&str> for Input {
    fn from(value: &str) -> Self {
        Self::user(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: serde_json::Value,
    pub result: Result<ToolOutput, String>,
}

/// Opaque continuation data. Only its originating protocol and model interpret it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continuation {
    pub protocol: String,
    pub model: String,
    pub data: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Item {
    Text(String),
    Thought { text: String, elapsed_seconds: u64 },
    ToolCall(ToolCall),
    Continuation(Continuation),
}

impl Item {
    pub fn tool_call(&self) -> Option<&ToolCall> {
        match self {
            Self::ToolCall(call) => Some(call),
            _ => None,
        }
    }
}

/// Durable execution statistics. The completed tool-call count is derived from
/// confirmed tool Parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Locally measured time from first output to response end, summed across
    /// model attempts (including retries and compaction). Zero means no measured
    /// output or an interval shorter than one millisecond.
    pub generation_ms: u64,
}

impl Usage {
    pub fn covers(self, previous: Self) -> bool {
        self.input_tokens >= previous.input_tokens
            && self.output_tokens >= previous.output_tokens
            && self.generation_ms >= previous.generation_ms
    }

    #[must_use]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            generation_ms: self.generation_ms.saturating_add(other.generation_ms),
        }
    }
}

/// Execution-local model projection. It has no persistence, totals or lifecycle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelContext {
    summary: Option<String>,
    history: Vec<(Arc<Input>, Vec<Arc<Item>>)>,
    current: Option<(Arc<Input>, Vec<Arc<Item>>)>,
}
impl ModelContext {
    /// A changed context prefix invalidates opaque provider continuations.
    pub fn with_summary(mut self, summary: String) -> Self {
        self.summary = Some(summary);
        self.invalidate_continuations();
        self
    }
    /// Replace a confirmed history prefix while preserving the latest current
    /// exchange, including tool results appended after the plan was created.
    pub fn compact(
        &mut self,
        history_count: usize,
        summary: String,
    ) -> Result<(), crate::AshError> {
        if history_count > self.history.len() {
            return Err(crate::AppError::Conflict.into());
        }
        self.history.drain(..history_count);
        self.summary = Some(summary);
        self.invalidate_continuations();
        Ok(())
    }
    fn invalidate_continuations(&mut self) {
        for (_, items) in self.history.iter_mut().chain(self.current.iter_mut()) {
            items.retain(|item| !matches!(item.as_ref(), Item::Continuation(_)));
        }
    }
    pub fn with_current(mut self, input: impl Into<Arc<Input>>, items: Vec<Arc<Item>>) -> Self {
        self.current = Some((input.into(), items));
        self
    }
    pub fn push(&mut self, input: Input, items: Vec<Arc<Item>>) {
        self.history.push((Arc::new(input), items));
    }
    pub fn append_current(
        &mut self,
        items: impl IntoIterator<Item = Arc<Item>>,
    ) -> Result<(), crate::AshError> {
        let (_, output) = self.current.as_mut().ok_or(crate::AppError::Conflict)?;
        output.extend(items);
        Ok(())
    }
    pub fn without_current(mut self) -> Self {
        self.current = None;
        self
    }
    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }
    pub fn history(&self) -> &[(Arc<Input>, Vec<Arc<Item>>)] {
        &self.history
    }
    pub fn current(&self) -> Option<(&Input, &[Arc<Item>])> {
        self.current
            .as_ref()
            .map(|(input, items)| (input.as_ref(), items.as_slice()))
    }
    pub fn compact_prompt(&self) -> Result<Option<String>, serde_json::Error> {
        if self.history.is_empty() {
            return Ok(None);
        }
        let history = self
            .history
            .iter()
            .map(|(input, items)| {
                let outputs = summary_items(items);
                serde_json::json!({"input": Input {content: summary_content(&input.content)}, "outputs": outputs})
            })
            .collect::<Vec<_>>();
        serde_json::to_string(
            &serde_json::json!({"previous_summary": self.summary, "history": history}),
        )
        .map(Some)
    }
}

fn summary_content(content: &[Content]) -> Vec<Content> {
    content
        .iter()
        .map(|part| match part {
            Content::Text(_) => part.clone(),
            Content::Image { media_type, .. } => {
                Content::Text(format!("[Image omitted from summary: {media_type}]"))
            }
        })
        .collect()
}

fn summary_items(items: &[Arc<Item>]) -> Vec<Item> {
    items
        .iter()
        .filter_map(|item| match item.as_ref() {
            Item::Continuation(_) => None,
            Item::ToolCall(call) => {
                let mut call = call.clone();
                if let Ok(output) = &mut call.result {
                    output.attachments = summary_content(&output.attachments);
                    for message in &mut output.messages {
                        message.input.content = summary_content(&message.input.content);
                    }
                }
                Some(Item::ToolCall(call))
            }
            item => Some(item.clone()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_drops_surrounding_whitespace_but_keeps_internal_newlines() {
        let input = Input {
            content: vec![
                Content::Image {
                    media_type: "image/png".into(),
                    data: std::sync::Arc::<[u8]>::from(vec![1]),
                },
                Content::Text("  \nHello\nworld  ".into()),
            ],
        };
        assert_eq!(input.title(), Some("Hello\nworld"));
        assert_eq!(Input::user("   ").title(), None);
    }

    #[test]
    fn into_text_moves_a_single_segment_and_joins_the_rest() {
        let single = Input::user("answer");
        assert_eq!(single.clone().into_text(), single.text());
        let mixed = Input {
            content: vec![
                Content::Text("a".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: std::sync::Arc::<[u8]>::from(vec![1]),
                },
            ],
        };
        assert_eq!(mixed.clone().into_text(), mixed.text());
    }

    fn continuation() -> Item {
        Item::Continuation(Continuation {
            protocol: "test".into(),
            model: "model".into(),
            data: serde_json::json!({"signature":"private-token"}),
        })
    }

    #[test]
    fn a_changed_summary_preserves_exchanges_but_invalidates_provider_continuations() {
        let items = vec![
            Arc::new(Item::Text("retained answer".into())),
            Arc::new(continuation()),
        ];
        let mut context =
            ModelContext::default().with_current(Input::user("current input"), items.clone());
        context.push("previous input".into(), items.clone());
        let context = context.with_summary("new summary".into());
        assert_eq!(context.history()[0].0.text(), "previous input");
        assert_eq!(context.current().unwrap().0.text(), "current input");
        assert_eq!(context.history()[0].1, vec![items[0].clone()]);
        assert_eq!(context.current().unwrap().1, context.history()[0].1);
        assert_eq!(items.len(), 2, "the original shared items remain immutable");
    }

    #[test]
    fn summary_input_keeps_tool_exchanges_without_image_payloads_or_private_continuations() {
        let image = Content::Image {
            media_type: "image/png".into(),
            data: b"huge-base64-image".as_slice().into(),
        };
        let mut context = ModelContext::default();
        context.push(
            Input {
                content: vec![image.clone()],
            },
            vec![
                Arc::new(continuation()),
                Arc::new(Item::ToolCall(ToolCall {
                    id: ToolCallId::from_provider("call"),
                    name: "read".into(),
                    arguments: serde_json::json!({"path":"picture.png"}),
                    result: Ok(ToolOutput {
                        text: "tool result".into(),
                        attachments: vec![image],
                        ..Default::default()
                    }),
                })),
            ],
        );
        let prompt = context.compact_prompt().unwrap().unwrap();
        assert!(prompt.contains("picture.png") && prompt.contains("tool result"));
        assert!(prompt.contains("Image omitted from summary: image/png"));
        assert!(!prompt.contains("huge-base64-image") && !prompt.contains("private-token"));
        assert_eq!(context.history()[0].1.len(), 2);
    }
}
