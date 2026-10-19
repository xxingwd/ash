use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{Content, ToolCallId, ToolOutput};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub content: Vec<Content>,
}

impl Input {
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

    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .map(Content::display_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.content.iter().find_map(|content| match content {
            Content::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
            Content::Text(_) | Content::Image { .. } => None,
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
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Thought { .. } | Self::ToolCall(_) | Self::Continuation(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub items: Vec<Item>,
}

impl Step {
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.items.iter().filter_map(|item| match item {
            Item::ToolCall(call) => Some(call),
            Item::Text(_) | Item::Thought { .. } | Item::Continuation(_) => None,
        })
    }
}

/// Durable statistics reported by the provider. The completed tool-call count
/// is derived from committed Output entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnStats {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub generation_ms: u64,
}

impl TurnStats {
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
    history: Vec<(Arc<Input>, Vec<Arc<Step>>)>,
    current: Option<(Arc<Input>, Vec<Arc<Step>>)>,
}
impl ModelContext {
    /// A changed context prefix invalidates opaque provider continuations.
    pub fn with_summary(mut self, summary: String) -> Self {
        self.summary = Some(summary);
        for (_, steps) in self.history.iter_mut().chain(self.current.iter_mut()) {
            for step in steps {
                if step
                    .items
                    .iter()
                    .any(|item| matches!(item, Item::Continuation(_)))
                {
                    Arc::make_mut(step)
                        .items
                        .retain(|item| !matches!(item, Item::Continuation(_)));
                }
            }
        }
        self
    }
    pub fn with_current(mut self, input: impl Into<Arc<Input>>, steps: Vec<Arc<Step>>) -> Self {
        self.current = Some((input.into(), steps));
        self
    }
    pub fn push(&mut self, input: Input, steps: Vec<Arc<Step>>) {
        self.history.push((Arc::new(input), steps));
    }
    pub fn append_current(&mut self, step: Arc<Step>) -> Result<(), crate::AshError> {
        let (_, steps) = self.current.as_mut().ok_or(crate::AppError::Conflict)?;
        steps.push(step);
        Ok(())
    }
    pub fn without_current(mut self) -> Self {
        self.current = None;
        self
    }
    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }
    pub fn turns(&self) -> &[(Arc<Input>, Vec<Arc<Step>>)] {
        &self.history
    }
    pub fn current(&self) -> Option<(&Input, &[Arc<Step>])> {
        self.current
            .as_ref()
            .map(|(input, steps)| (input.as_ref(), steps.as_slice()))
    }
    pub fn compact_prompt(&self) -> Result<Option<String>, serde_json::Error> {
        if self.history.is_empty() {
            return Ok(None);
        }
        let history = self
            .history
            .iter()
            .map(|(input, steps)| {
                let outputs = steps.iter().map(|step| summary_step(step)).collect::<Vec<_>>();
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

fn summary_step(step: &Step) -> Step {
    let items = step
        .items
        .iter()
        .filter_map(|item| match item {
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
        .collect();
    Step { items }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn continuation() -> Item {
        Item::Continuation(Continuation {
            protocol: "test".into(),
            model: "model".into(),
            data: serde_json::json!({"signature":"private-token"}),
        })
    }

    #[test]
    fn a_changed_summary_preserves_exchanges_but_invalidates_provider_continuations() {
        let step = Arc::new(Step {
            items: vec![Item::Text("retained answer".into()), continuation()],
        });
        let mut context =
            ModelContext::default().with_current(Input::user("current input"), vec![step.clone()]);
        context.push("previous input".into(), vec![step.clone()]);
        let context = context.with_summary("new summary".into());
        assert_eq!(context.turns()[0].0.text(), "previous input");
        assert_eq!(context.current().unwrap().0.text(), "current input");
        assert_eq!(
            context.turns()[0].1[0].items,
            vec![Item::Text("retained answer".into())]
        );
        assert_eq!(
            context.current().unwrap().1[0].items,
            context.turns()[0].1[0].items
        );
        assert_eq!(
            step.items.len(),
            2,
            "the original shared step remains immutable"
        );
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
            vec![Arc::new(Step {
                items: vec![
                    continuation(),
                    Item::ToolCall(ToolCall {
                        id: ToolCallId::from_provider("call"),
                        name: "read".into(),
                        arguments: serde_json::json!({"path":"picture.png"}),
                        result: Ok(ToolOutput {
                            text: "tool result".into(),
                            attachments: vec![image],
                            ..Default::default()
                        }),
                    }),
                ],
            })],
        );
        let prompt = context.compact_prompt().unwrap().unwrap();
        assert!(prompt.contains("picture.png") && prompt.contains("tool result"));
        assert!(prompt.contains("Image omitted from summary: image/png"));
        assert!(!prompt.contains("huge-base64-image") && !prompt.contains("private-token"));
        assert_eq!(context.turns()[0].1[0].items.len(), 2);
    }
}
