use crate::{Content, ModelItem, StopReason, ToolCall, ToolCallId, ToolOutput};
use serde::{Deserialize, Serialize};

use crate::{MessageId, PartId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Normal,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum MessageResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
    /// Materialized history from editing an earlier input; not a model invocation.
    Preserved,
    Interrupted,
    Truncated,
    Failed(String),
}
impl MessageResult {
    pub fn pauses_queue(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Interrupted)
    }
}

/// Stored with its Part, interpreted only by the originating provider adapter.
/// Public DTOs deliberately have no equivalent field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderData {
    pub tools_hash: Option<String>,
    pub route: String,
    pub protocol: String,
    pub model: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub id: PartId,
    pub body: PartBody,
    pub provider: Option<ProviderData>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PartBody {
    Received {
        input_ids: Vec<MessageId>,
    },
    ContextBaseline {
        values: Vec<crate::ContextRecord>,
        system: String,
    },
    Context {
        update: crate::ContextRecord,
    },
    ResponseEnd {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget: Option<crate::BudgetCheckpoint>,
    },
    ContinuationReset,
    Text {
        text: String,
    },
    Image {
        media_type: String,
        data: std::sync::Arc<[u8]>,
        alt: Option<String>,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
    },
    Tool {
        call_id: ToolCallId,
        name: String,
        preview: Box<crate::ToolPreview>,
        progress: ToolProgress,
    },
    Summary {
        progress: SummaryProgress,
    },
}

impl PartBody {
    /// Prompt-window and provider replay state, excluded from public process views.
    pub fn is_internal(&self) -> bool {
        matches!(
            self,
            Self::ContextBaseline { .. } | Self::ResponseEnd { .. } | Self::ContinuationReset
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SummaryProgress {
    Running {
        started_at: String,
    },
    Finished {
        text: String,
        covered_through: MessageId,
        covered_part: Option<PartId>,
        elapsed_seconds: u64,
    },
    Failed {
        elapsed_seconds: u64,
        error: String,
    },
    Cancelled {
        elapsed_seconds: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolProgress {
    Preparing {
        input_text: String,
    },
    Running {
        input: serde_json::Value,
    },
    Finished {
        input: serde_json::Value,
        result: Result<ToolOutput, String>,
    },
}

impl ToolProgress {
    pub fn input_byte_len(&self) -> usize {
        match self {
            Self::Preparing { input_text } => input_text.len(),
            Self::Running { input } | Self::Finished { input, .. } => json_byte_len(input),
        }
    }
}

/// Compact JSON length. `Value`'s `Display` uses the same writer, without allocating it.
fn json_byte_len(value: &serde_json::Value) -> usize {
    let mut counter = crate::ByteCount(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

impl Part {
    /// Owned payload bytes, counting image content without JSON integer arrays.
    pub fn byte_len(&self) -> usize {
        let payload = match &self.body {
            PartBody::ContextBaseline { values, system } => values
                .iter()
                .map(crate::ContextRecord::byte_len)
                .fold(system.len(), usize::saturating_add),
            PartBody::Context { update } => update.byte_len(),
            PartBody::ResponseEnd { budget } => budget.as_ref().map_or(0, |checkpoint| {
                let mut count = crate::ByteCount(0);
                let _ = serde_json::to_writer(&mut count, checkpoint);
                count.0
            }),
            PartBody::ContinuationReset => 0,
            PartBody::Received { input_ids } => input_ids.len() * std::mem::size_of::<MessageId>(),
            PartBody::Text { text } | PartBody::Reasoning { text, .. } => text.len(),
            PartBody::Summary { progress } => match progress {
                SummaryProgress::Running { started_at } => started_at.len(),
                SummaryProgress::Finished { text, .. } => text.len(),
                SummaryProgress::Failed { error, .. } => error.len(),
                SummaryProgress::Cancelled { .. } => 0,
            },
            PartBody::Image {
                media_type,
                data,
                alt,
            } => media_type
                .len()
                .saturating_add(data.len())
                .saturating_add(alt.as_ref().map_or(0, String::len)),
            PartBody::Tool {
                call_id,
                name,
                preview,
                progress,
            } => {
                let payload = match progress {
                    ToolProgress::Preparing { input_text } => input_text.len(),
                    ToolProgress::Running { input } => json_byte_len(input),
                    ToolProgress::Finished { input, result } => json_byte_len(input)
                        .saturating_add(match result {
                            Ok(output) => output.byte_len(),
                            Err(error) => error.len(),
                        }),
                };
                call_id
                    .as_str()
                    .len()
                    .saturating_add(name.len())
                    .saturating_add(preview.byte_len())
                    .saturating_add(payload)
            }
        };
        let provider = self.provider.as_ref().map_or(0, |data| {
            data.route
                .len()
                .saturating_add(data.protocol.len())
                .saturating_add(data.model.len())
                .saturating_add(data.tools_hash.as_ref().map_or(0, String::len))
                .saturating_add(json_byte_len(&data.data))
        });
        std::mem::size_of::<Self>()
            .saturating_add(payload)
            .saturating_add(provider)
    }

    pub fn new(body: PartBody) -> Self {
        Self {
            id: PartId::new(),
            body,
            provider: None,
        }
    }
    pub fn text(text: impl Into<String>) -> Self {
        Self::new(PartBody::Text { text: text.into() })
    }
    pub fn is_confirmable(&self) -> bool {
        if let PartBody::Received { input_ids } = &self.body {
            return !input_ids.is_empty()
                && input_ids
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == input_ids.len();
        }
        !matches!(
            self.body,
            PartBody::Tool {
                progress: ToolProgress::Preparing { .. } | ToolProgress::Running { .. },
                ..
            } | PartBody::Summary {
                progress: SummaryProgress::Running { .. },
                ..
            }
        )
    }
    pub fn summary(&self) -> Option<(&str, MessageId)> {
        match &self.body {
            PartBody::Summary {
                progress:
                    SummaryProgress::Finished {
                        text,
                        covered_through,
                        ..
                    },
            } => Some((text, *covered_through)),
            _ => None,
        }
    }
    pub fn content(&self) -> Option<Content> {
        match &self.body {
            PartBody::Text { text } => Some(Content::Text(text.clone())),
            PartBody::Image {
                media_type, data, ..
            } => Some(Content::Image {
                media_type: media_type.clone(),
                data: data.clone(),
            }),
            _ => None,
        }
    }
    pub fn tool_call(&self) -> Option<ToolCall> {
        match &self.body {
            PartBody::Tool {
                call_id,
                name,
                progress: ToolProgress::Finished { input, result },
                ..
            } => Some(ToolCall {
                id: call_id.clone(),
                name: name.clone(),
                arguments: input.clone(),
                result: result.clone(),
            }),
            _ => None,
        }
    }
    /// Project into a provider request after invalidating changed context prefixes.
    /// Opaque data must never cross a route, protocol or model boundary.
    pub fn model_items(&self, route: &str, protocol: &str, model: &str) -> Vec<ModelItem> {
        let mut items = match &self.body {
            PartBody::Context { update } => vec![ModelItem::Context(update.clone())],
            PartBody::ResponseEnd { .. } => vec![ModelItem::ResponseEnd],
            PartBody::ContinuationReset => vec![ModelItem::ContinuationReset],
            PartBody::Text { text } => vec![ModelItem::Text(text.clone())],
            PartBody::Reasoning {
                text,
                elapsed_seconds,
            } if !text.is_empty() => vec![ModelItem::Thought {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
            }],
            PartBody::Tool { .. } => self
                .tool_call()
                .map(ModelItem::ToolCall)
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        if let Some(data) = self
            .provider
            .as_ref()
            .filter(|data| data.route == route && data.protocol == protocol && data.model == model)
        {
            items.push(ModelItem::Continuation(crate::Continuation {
                tools_hash: data.tools_hash.clone(),
                protocol: data.protocol.clone(),
                model: data.model.clone(),
                data: data.data.clone(),
            }));
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn context_parts_preserve_the_frozen_system_body_and_update_message() {
        let record = crate::ContextRecord {
            update: crate::ContextUpdate::Section {
                source: "module".into(),
                key: "guidance".into(),
                text: Some("typed source".into()),
            },
            text: "frozen section body".into(),
            model_text: "frozen update message".into(),
        };
        let baseline = PartBody::ContextBaseline {
            values: vec![record.clone()],
            system: "frozen complete system".into(),
        };
        let update = PartBody::Context {
            update: record.clone(),
        };
        insta::assert_json_snapshot!([&baseline, &update], @r#"
        [
          {
            "kind": "context_baseline",
            "values": [
              {
                "update": {
                  "kind": "section",
                  "source": "module",
                  "key": "guidance",
                  "text": "typed source"
                },
                "text": "frozen section body",
                "model_text": "frozen update message"
              }
            ],
            "system": "frozen complete system"
          },
          {
            "kind": "context",
            "update": {
              "update": {
                "kind": "section",
                "source": "module",
                "key": "guidance",
                "text": "typed source"
              },
              "text": "frozen section body",
              "model_text": "frozen update message"
            }
          }
        ]
        "#);
        for body in [&baseline, &update] {
            let stored = serde_json::to_value(body).unwrap();
            assert_eq!(serde_json::from_value::<PartBody>(stored).unwrap(), *body);
        }
        assert!(Part::new(baseline)
            .model_items("route", "protocol", "model")
            .is_empty());
        assert_eq!(
            Part::new(update).model_items("route", "protocol", "model"),
            [ModelItem::Context(record)]
        );
    }

    #[test]
    fn context_baselines_require_a_frozen_system_and_records_require_both_text_fields() {
        let record: crate::ContextRecord =
            crate::ContextUpdate::Instructions { files: vec![] }.into();
        let baseline = serde_json::json!({
            "kind": "context_baseline", "values": [record], "system": "frozen system"
        });
        let mut missing_system = baseline.clone();
        missing_system.as_object_mut().unwrap().remove("system");
        assert!(serde_json::from_value::<PartBody>(missing_system).is_err());
        for field in ["text", "model_text"] {
            let mut missing_text = baseline.clone();
            missing_text["values"][0]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(serde_json::from_value::<PartBody>(missing_text).is_err());
        }
    }

    #[test]
    fn response_boundaries_and_continuation_resets_are_durable_model_items() {
        let markers = [
            PartBody::ResponseEnd { budget: None },
            PartBody::ContinuationReset,
        ];
        insta::assert_json_snapshot!(markers, @r#"
        [
          {
            "kind": "response_end"
          },
          {
            "kind": "continuation_reset"
          }
        ]
        "#);
        for (body, item) in markers
            .into_iter()
            .zip([ModelItem::ResponseEnd, ModelItem::ContinuationReset])
        {
            let restored: PartBody =
                serde_json::from_value(serde_json::to_value(&body).unwrap()).unwrap();
            assert_eq!(restored, body);
            let part = Part::new(restored);
            assert!(part.is_confirmable());
            assert_eq!(part.byte_len(), std::mem::size_of::<Part>());
            assert_eq!(part.model_items("route", "protocol", "model"), [item]);
        }
    }

    #[test]
    fn baseline_byte_lengths_include_the_complete_frozen_system() {
        let empty = Part::new(PartBody::ContextBaseline {
            values: vec![],
            system: String::new(),
        });
        let full = Part::new(PartBody::ContextBaseline {
            values: vec![],
            system: "x".repeat(10_000),
        });
        assert_eq!(full.byte_len(), empty.byte_len() + 10_000);
    }

    #[test]
    fn input_modes_round_trip() {
        for (mode, expected) in [
            (crate::InputMode::Followup, "followup"),
            (crate::InputMode::Steer, "steer"),
            (crate::InputMode::Inject, "inject"),
        ] {
            assert_eq!(serde_json::to_value(mode).unwrap(), json!(expected));
            assert_eq!(
                serde_json::from_value::<crate::InputMode>(json!(expected)).unwrap(),
                mode
            );
        }
    }

    #[test]
    fn preserved_result_round_trips_as_its_own_execution_outcome() {
        let encoded = serde_json::to_value(MessageResult::Preserved).unwrap();
        assert_eq!(encoded, json!({"kind": "preserved"}));
        assert_eq!(
            serde_json::from_value::<MessageResult>(encoded).unwrap(),
            MessageResult::Preserved
        );
    }

    #[test]
    fn live_summaries_cannot_be_confirmed_and_require_explicit_progress() {
        assert!(serde_json::from_value::<PartBody>(json!({
            "kind": "summary", "text": "old summary", "covered_through": MessageId::new(),
        }))
        .is_err());
        let part = Part::new(PartBody::Summary {
            progress: SummaryProgress::Running {
                started_at: String::new(),
            },
        });
        assert!(!part.is_confirmable());
        assert_eq!(part.summary(), None);
    }

    #[test]
    fn received_parts_have_only_local_identities_and_require_a_nonempty_unique_batch() {
        let id = MessageId::from(uuid::Uuid::from_u128(1));
        insta::assert_json_snapshot!(PartBody::Received { input_ids: vec![id] }, @r#"
        {
          "kind": "received",
          "input_ids": [
            "00000000-0000-0000-0000-000000000001"
          ]
        }
        "#);
        for ids in [vec![], vec![id, id]] {
            assert!(!Part::new(PartBody::Received { input_ids: ids }).is_confirmable());
        }
        assert!(Part::new(PartBody::Received {
            input_ids: vec![id]
        })
        .is_confirmable());
    }

    #[test]
    fn json_byte_len_matches_compact_display_without_allocating_the_string() {
        for value in [
            json!(null),
            json!("quote \" and 界"),
            json!({"nested": [1, true]}),
        ] {
            assert_eq!(json_byte_len(&value), value.to_string().len());
        }
    }

    #[test]
    fn image_parts_keep_bytes_mime_and_array_order() {
        let parts = vec![
            Part::text("look"),
            Part::new(PartBody::Image {
                media_type: "image/png".into(),
                data: vec![0, 1, 2, 255].into(),
                alt: None,
            }),
            Part::text("then answer"),
        ];
        let restored: Vec<Part> =
            serde_json::from_value(serde_json::to_value(&parts).unwrap()).unwrap();
        assert_eq!(restored, parts);
        assert_eq!(
            restored
                .iter()
                .filter_map(Part::content)
                .collect::<Vec<_>>(),
            [
                Content::Text("look".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: vec![0, 1, 2, 255].into(),
                },
                Content::Text("then answer".into()),
            ]
        );
    }

    #[test]
    fn signed_reasoning_round_trips_privately_without_replacing_display_text() {
        let mut part = Part::new(PartBody::Reasoning {
            text: "displayed reasoning".into(),
            elapsed_seconds: 2,
        });
        part.provider = Some(ProviderData {
            tools_hash: None,
            route: "provider/model".into(),
            protocol: "anthropic".into(),
            model: "api-model".into(),
            data: json!({"type":"thinking","thinking":"exact thinking","signature":"private-signature"}),
        });
        let restored: Part = serde_json::from_value(serde_json::to_value(&part).unwrap()).unwrap();
        assert_eq!(restored, part);
        let items = restored.model_items("provider/model", "anthropic", "api-model");
        assert!(
            matches!(&items[0], ModelItem::Thought { text, .. } if text == "displayed reasoning")
        );
        assert!(
            matches!(&items[1], ModelItem::Continuation(data) if data.data["signature"] == "private-signature")
        );
        for (route, protocol, model) in [
            ("other-provider/model", "anthropic", "api-model"),
            ("provider/model", "responses", "api-model"),
            ("provider/model", "anthropic", "other-model"),
        ] {
            let items = restored.model_items(route, protocol, model);
            assert!(
                matches!(items.as_slice(), [ModelItem::Thought { text, .. }] if text == "displayed reasoning")
            );
        }
    }

    #[test]
    fn provider_data_stored_without_a_tools_hash_still_deserializes() {
        let stored = serde_json::json!({"route":"provider/model","protocol":"anthropic","model":"api-model","data":{}});
        let provider: ProviderData = serde_json::from_value(stored).unwrap();
        assert_eq!(provider.tools_hash, None);
        assert_eq!(provider.route, "provider/model");
    }

    #[test]
    fn failures_pause_the_queue_while_cancellation_and_normal_completion_do_not() {
        assert!(MessageResult::Failed("model configuration".into()).pauses_queue());
        assert!(MessageResult::Interrupted.pauses_queue());
        assert!(!MessageResult::Cancelled.pauses_queue());
        assert!(!MessageResult::Preserved.pauses_queue());
        assert!(!MessageResult::Truncated.pauses_queue());
        assert!(!MessageResult::Stopped(StopReason::EndTurn).pauses_queue());
        assert!(!MessageResult::Yielded.pauses_queue());
    }
}
