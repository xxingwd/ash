use crate::{ModelItem, ToolCall, ToolOutput};
use serde::{Deserialize, Serialize};

use crate::{ItemBody, ItemId, ItemSummary, MessageContent, MessageSource, PartId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Normal,
    Compaction,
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
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum PartBody {
    Received { input_ids: Vec<ItemId> },
    Output(ItemBody),
}

impl PartBody {
    pub fn output(&self) -> Option<&ItemBody> {
        match self {
            Self::Output(body) => Some(body),
            Self::Received { .. } => None,
        }
    }

    pub fn output_mut(&mut self) -> Option<&mut ItemBody> {
        match self {
            Self::Output(body) => Some(body),
            Self::Received { .. } => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self.output()? {
            ItemBody::Message { content, .. } => match content.as_slice() {
                [MessageContent::Text { text }] => Some(text),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn stream_text_mut(&mut self) -> Option<&mut String> {
        match self.output_mut()? {
            ItemBody::Message { content, .. } => match content.as_mut_slice() {
                [MessageContent::Text { text }] => Some(text),
                _ => None,
            },
            ItemBody::Reasoning { text, .. } => Some(text),
            _ => None,
        }
    }

    /// Prompt-window and provider replay state, excluded from public process views.
    pub fn is_internal(&self) -> bool {
        matches!(
            self.output(),
            Some(
                ItemBody::ContextBaseline { .. }
                    | ItemBody::ResponseEnd { .. }
                    | ItemBody::ContinuationReset
            )
        )
    }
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
            PartBody::Received { input_ids } => input_ids
                .len()
                .saturating_mul(std::mem::size_of::<ItemId>()),
            PartBody::Output(body) => match body {
                ItemBody::ContextBaseline { values, system } => values
                    .iter()
                    .map(crate::ContextRecord::byte_len)
                    .fold(system.len(), usize::saturating_add),
                ItemBody::Context { update } => update.byte_len(),
                ItemBody::ResponseEnd { budget } => budget.as_ref().map_or(0, |checkpoint| {
                    let mut count = crate::ByteCount(0);
                    let _ = serde_json::to_writer(&mut count, checkpoint);
                    count.0
                }),
                ItemBody::ContinuationReset => 0,
                ItemBody::Reasoning { text, .. } => text.len(),
                ItemBody::Summary { progress } => match progress {
                    ItemSummary::Running { started_at } => started_at.len(),
                    ItemSummary::Finished { text, .. } => text.len(),
                    ItemSummary::Failed { error, .. } => error.len(),
                    ItemSummary::Cancelled { .. } => 0,
                },
                ItemBody::Message { content, .. } => content
                    .iter()
                    .map(|content| match content {
                        MessageContent::Text { text } => text.len(),
                        MessageContent::Image {
                            media_type,
                            data,
                            alt,
                        } => media_type
                            .len()
                            .saturating_add(data.len())
                            .saturating_add(alt.as_ref().map_or(0, String::len)),
                    })
                    .fold(0, usize::saturating_add),
                ItemBody::Tool {
                    call_id,
                    name,
                    preview,
                    progress,
                } => {
                    let result = match progress {
                        ToolProgress::Finished { result, .. } => match result {
                            Ok(output) => output.byte_len(),
                            Err(error) => error.len(),
                        },
                        _ => 0,
                    };
                    call_id
                        .as_str()
                        .len()
                        .saturating_add(name.len())
                        .saturating_add(preview.byte_len())
                        .saturating_add(progress.input_byte_len())
                        .saturating_add(result)
                }
            },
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

    pub fn new(body: ItemBody) -> Self {
        Self {
            id: PartId::new(),
            body: PartBody::Output(body),
            provider: None,
        }
    }

    pub fn assistant_message(content: MessageContent) -> ItemBody {
        ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![content],
            submission: None,
            reply_to: None,
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self::new(Self::assistant_message(MessageContent::Text {
            text: text.into(),
        }))
    }

    /// Live output only emits single assistant text/image items without submitted input or references.
    pub fn is_valid(&self) -> bool {
        match &self.body {
            PartBody::Received { input_ids } => {
                self.provider.is_none()
                    && !input_ids.is_empty()
                    && input_ids
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        == input_ids.len()
            }
            PartBody::Output(ItemBody::Message {
                source,
                content,
                submission,
                reply_to,
            }) => {
                matches!(source, MessageSource::Assistant)
                    && content.len() == 1
                    && submission.is_none()
                    && reply_to.is_none()
            }
            PartBody::Output(_) => true,
        }
    }

    pub fn is_confirmable(&self) -> bool {
        self.is_valid()
            && !matches!(
                self.body.output(),
                Some(
                    ItemBody::Tool {
                        progress: ToolProgress::Preparing { .. } | ToolProgress::Running { .. },
                        ..
                    } | ItemBody::Summary {
                        progress: ItemSummary::Running { .. }
                    }
                )
            )
    }

    pub fn tool_call(&self) -> Option<ToolCall> {
        match self.body.output()? {
            ItemBody::Tool {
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
        let mut items = match self.body.output() {
            Some(ItemBody::Context { update }) => vec![ModelItem::Context(update.clone())],
            Some(ItemBody::ResponseEnd { .. }) => vec![ModelItem::ResponseEnd],
            Some(ItemBody::ContinuationReset) => vec![ModelItem::ContinuationReset],
            Some(ItemBody::Message { content, .. }) => match content.as_slice() {
                [MessageContent::Text { text }] => vec![ModelItem::Text(text.clone())],
                _ => Vec::new(),
            },
            Some(ItemBody::Reasoning {
                text,
                elapsed_seconds,
            }) if !text.is_empty() => vec![ModelItem::Thought {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
            }],
            Some(ItemBody::Tool { .. }) => self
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
    fn execution_messages_require_one_assistant_content_without_submission_or_reply() {
        let part = Part::text("answer");
        assert!(part.is_confirmable());
        for (source, contents) in [
            (MessageSource::User, 1),
            (MessageSource::Assistant, 0),
            (MessageSource::Assistant, 2),
        ] {
            let part = Part::new(ItemBody::Message {
                source,
                content: vec![
                    MessageContent::Text {
                        text: "answer".into()
                    };
                    contents
                ],
                submission: None,
                reply_to: None,
            });
            assert!(!part.is_confirmable());
        }
    }

    #[test]
    fn input_receipts_cannot_carry_provider_state() {
        let receipt = Part {
            id: PartId::new(),
            body: PartBody::Received {
                input_ids: vec![ItemId::new()],
            },
            provider: Some(ProviderData {
                tools_hash: None,
                route: "route".into(),
                protocol: "protocol".into(),
                model: "model".into(),
                data: json!({"opaque": true}),
            }),
        };
        assert!(!receipt.is_confirmable());
    }

    #[test]
    fn image_output_counts_binary_bytes_and_metadata() {
        let bytes = 8 * 1024 * 1024;
        let part = Part::new(Part::assistant_message(MessageContent::Image {
            media_type: "image/png".into(),
            data: vec![255; bytes].into(),
            alt: Some("image".into()),
        }));
        assert_eq!(
            part.byte_len(),
            std::mem::size_of::<Part>() + bytes + "image/png".len() + "image".len()
        );
    }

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
        let baseline = ItemBody::ContextBaseline {
            values: vec![record.clone()],
            system: "frozen complete system".into(),
        };
        let update = ItemBody::Context {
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
            assert_eq!(serde_json::from_value::<ItemBody>(stored).unwrap(), *body);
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
        assert!(serde_json::from_value::<ItemBody>(missing_system).is_err());
        for field in ["text", "model_text"] {
            let mut missing_text = baseline.clone();
            missing_text["values"][0]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(serde_json::from_value::<ItemBody>(missing_text).is_err());
        }
    }

    #[test]
    fn response_boundaries_and_continuation_resets_are_durable_model_items() {
        let markers = [
            ItemBody::ResponseEnd { budget: None },
            ItemBody::ContinuationReset,
        ];
        insta::assert_json_snapshot!(markers, @r#"
        [
          {
            "kind": "response_end",
            "budget": null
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
            let restored: ItemBody =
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
        let empty = Part::new(ItemBody::ContextBaseline {
            values: vec![],
            system: String::new(),
        });
        let full = Part::new(ItemBody::ContextBaseline {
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
    fn live_summaries_cannot_be_confirmed_and_require_explicit_progress() {
        assert!(serde_json::from_value::<ItemBody>(json!({
            "kind": "summary", "text": "old summary", "covered_through": crate::MessageId::new(),
        }))
        .is_err());
        let part = Part::new(ItemBody::Summary {
            progress: ItemSummary::Running {
                started_at: String::new(),
            },
        });
        assert!(!part.is_confirmable());
    }

    #[test]
    fn received_parts_have_only_local_identities_and_require_a_nonempty_unique_batch() {
        let id = ItemId::from(uuid::Uuid::from_u128(1));
        insta::assert_json_snapshot!(PartBody::Received { input_ids: vec![id] }, @r#"
        {
          "kind": "received",
          "value": {
            "input_ids": [
              "00000000-0000-0000-0000-000000000001"
            ]
          }
        }
        "#);
        for ids in [vec![], vec![id, id]] {
            assert!(!Part {
                id: PartId::new(),
                body: PartBody::Received { input_ids: ids },
                provider: None
            }
            .is_confirmable());
        }
        assert!(Part {
            id: PartId::new(),
            body: PartBody::Received {
                input_ids: vec![id]
            },
            provider: None
        }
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
            Part::new(Part::assistant_message(MessageContent::Image {
                media_type: "image/png".into(),
                data: vec![0, 1, 2, 255].into(),
                alt: None,
            })),
            Part::text("then answer"),
        ];
        let restored: Vec<Part> =
            serde_json::from_value(serde_json::to_value(&parts).unwrap()).unwrap();
        assert_eq!(restored, parts);
    }

    #[test]
    fn signed_reasoning_round_trips_privately_without_replacing_display_text() {
        let mut part = Part::new(ItemBody::Reasoning {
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
}
