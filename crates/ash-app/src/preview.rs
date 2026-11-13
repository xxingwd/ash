use ash_core::{Part, PartBody, PartId, SummaryProgress, ToolProgress};
use serde::{Deserialize, Serialize};

/// Maximum Unicode scalar values in each overview string. Full content belongs to history.
pub(crate) const PREVIEW_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepPreview {
    pub id: PartId,
    pub body: StepPreviewBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepPreviewBody {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Image {
        alt: Option<String>,
    },
    Tool {
        name: String,
        phase: StepPhase,
        waiting_for_agent: bool,
    },
    Summary {
        phase: StepPhase,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    Preparing,
    Running,
    Finished,
    Failed,
    Cancelled,
}

fn bounded(text: &str) -> String {
    text.chars().take(PREVIEW_CHARS).collect()
}

impl StepPreview {
    pub(crate) fn same_activity(&self, other: &Self) -> bool {
        if self.id != other.id {
            return false;
        }
        match (&self.body, &other.body) {
            (StepPreviewBody::Tool { phase: a, .. }, StepPreviewBody::Tool { phase: b, .. })
            | (StepPreviewBody::Summary { phase: a }, StepPreviewBody::Summary { phase: b }) => {
                a == b
            }
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }
    pub(crate) fn from_part(part: &Part) -> Option<Self> {
        let body = match &part.body {
            PartBody::Received { .. }
            | PartBody::Context { .. }
            | PartBody::ContextBaseline { .. }
            | PartBody::ResponseEnd { .. }
            | PartBody::ContinuationReset => return None,
            PartBody::Text { text } => StepPreviewBody::Text {
                text: bounded(text),
            },
            PartBody::Reasoning { text, .. } => StepPreviewBody::Reasoning {
                text: bounded(text),
            },
            PartBody::Image { alt, .. } => StepPreviewBody::Image {
                alt: alt.as_deref().map(bounded),
            },
            PartBody::Tool {
                name,
                preview,
                progress,
                ..
            } => {
                let phase = match progress {
                    ToolProgress::Preparing { .. } => StepPhase::Preparing,
                    ToolProgress::Running { .. } => StepPhase::Running,
                    ToolProgress::Finished { result: Ok(_), .. } => StepPhase::Finished,
                    ToolProgress::Finished { result: Err(_), .. } => StepPhase::Failed,
                };
                let waiting_for_agent =
                    matches!(progress, ToolProgress::Running { .. }) && preview.waiting_for_agent;
                StepPreviewBody::Tool {
                    name: bounded(name),
                    phase,
                    waiting_for_agent,
                }
            }
            PartBody::Summary { progress } => StepPreviewBody::Summary {
                phase: match progress {
                    SummaryProgress::Running { .. } => StepPhase::Running,
                    SummaryProgress::Finished { .. } => StepPhase::Finished,
                    SummaryProgress::Failed { .. } => StepPhase::Failed,
                    SummaryProgress::Cancelled { .. } => StepPhase::Cancelled,
                },
            },
        };
        Some(Self { id: part.id, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ToolCallId, ToolOutput};
    use serde_json::json;

    #[test]
    fn tool_preview_contains_phase_and_navigation_status_without_input_or_result() {
        let part = Part {
            id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
            provider: None,
            body: PartBody::Tool {
                preview: Default::default(),
                name: "send_message".into(),
                call_id: ToolCallId::new(),
                progress: ToolProgress::Finished {
                    input: json!({"message":"private input"}),
                    result: Ok(ToolOutput::from("private result")),
                },
            },
        };
        insta::assert_json_snapshot!(StepPreview::from_part(&part), @r#"
        {
          "id": "00000000-0000-0000-0000-000000000001",
          "body": {
            "kind": "tool",
            "name": "send_message",
            "phase": "finished",
            "waiting_for_agent": false
          }
        }
        "#);
    }
}
