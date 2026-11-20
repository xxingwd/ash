use ash_core::{ItemId, Part, PartBody, SummaryProgress, ToolProgress};
use serde::{Deserialize, Serialize};

/// Maximum Unicode scalar values in each overview string. Full content belongs to history.
pub(crate) const PREVIEW_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepPreview {
    pub id: ItemId,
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

fn step_phase(phase: crate::ItemPhase) -> StepPhase {
    match phase {
        crate::ItemPhase::Preparing => StepPhase::Preparing,
        crate::ItemPhase::Running => StepPhase::Running,
        crate::ItemPhase::Finished => StepPhase::Finished,
        crate::ItemPhase::Failed => StepPhase::Failed,
        crate::ItemPhase::Cancelled => StepPhase::Cancelled,
    }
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
    pub(crate) fn from_item(item: &ash_core::Item) -> Option<Self> {
        let mut budget = PREVIEW_CHARS;
        let view = crate::ItemOverview::new(item, crate::ItemDurability::Confirmed, &mut budget)?;
        Self::from_overview(&view)
    }
    pub(crate) fn from_overview(view: &crate::ItemOverview) -> Option<Self> {
        let body = match &view.body {
            crate::ItemPreview::Message {
                source: crate::MessageSourcePreview::Assistant,
                submission: None,
                content,
                ..
            } => match content.first()? {
                crate::MessageContentView::Text { text, .. } => StepPreviewBody::Text {
                    text: bounded(text),
                },
                crate::MessageContentView::Image { alt, .. } => StepPreviewBody::Image {
                    alt: alt.as_deref().map(bounded),
                },
            },
            crate::ItemPreview::Message { .. } => return None,
            crate::ItemPreview::Reasoning { text, .. } => StepPreviewBody::Reasoning {
                text: bounded(text),
            },
            crate::ItemPreview::Tool {
                name,
                phase,
                waiting_for_agent,
                ..
            } => StepPreviewBody::Tool {
                name: name.clone(),
                phase: step_phase(*phase),
                waiting_for_agent: *waiting_for_agent,
            },
            crate::ItemPreview::Summary { phase, .. } => StepPreviewBody::Summary {
                phase: step_phase(*phase),
            },
            crate::ItemPreview::Context { .. } => return None,
        };
        Some(Self { id: view.id, body })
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
        Some(Self {
            id: ItemId::from(uuid::Uuid::from(part.id)),
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ToolCallId, ToolOutput};
    use serde_json::json;

    #[test]
    fn incoming_messages_never_replace_the_latest_tool_step() {
        let session = ash_core::SessionId::new();
        let turn = ash_core::TurnId::new();
        let tool = ash_core::Item {
            id: ash_core::ItemId::new(),
            session_id: session,
            turn_id: turn,
            position: 0,
            provider: None,
            body: ash_core::ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "read".into(),
                preview: Default::default(),
                progress: ToolProgress::Running { input: json!({}) },
            },
        };
        let input = ash_core::Item {
            id: ash_core::ItemId::new(),
            session_id: session,
            turn_id: turn,
            position: 1,
            provider: None,
            body: ash_core::ItemBody::Message {
                source: ash_core::MessageSource::User,
                content: vec![ash_core::MessageContent::Image {
                    media_type: "image/png".into(),
                    data: vec![1].into(),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            },
        };
        let latest = [&tool, &input]
            .into_iter()
            .rev()
            .find_map(StepPreview::from_item)
            .unwrap();
        assert_eq!(latest.id, tool.id);
        assert!(matches!(latest.body, StepPreviewBody::Tool { .. }));
        assert!(StepPreview::from_item(&input).is_none());
        let mut submitted = input.clone();
        if let ash_core::ItemBody::Message {
            source, submission, ..
        } = &mut submitted.body
        {
            *source = ash_core::MessageSource::Assistant;
            *submission = Some(ash_core::Submission {
                original_branch_id: ash_core::BranchId::new(),
                original_mode: ash_core::InputMode::Followup,
                queue_order: ash_core::QueueOrder(1),
                created_at: "now".into(),
            });
        }
        assert!(StepPreview::from_item(&submitted).is_none());
    }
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
