//! Projection of confirmed schema-47 reasoning and tool facts into schema-7
//! Flat Item rows. History boundaries, positions, and writes belong to the
//! caller; this module only produces the persisted row payloads.

use ash_core::{Content, ItemBody, ToolCallId, ToolOutput, ToolPreview, ToolProgress};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;

const MAX_TOOL_BATCH: usize = 4;
const MAX_TOOL_PAYLOAD_BYTES: usize = 16 * 1024;
const MAX_TOOL_PREVIEW_BYTES: usize = 160;
const MAX_REASONING_BODY_BYTES: usize = 128 * 1024;
const MAX_REASONING_PREVIEW_BYTES: usize = 512;
const MAX_CONTENT_SLOTS: usize = 64;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("tool progress is not a confirmed finished result")]
    UnfinishedTool,
    #[error("tool batch must satisfy 0 < count <= 4 and index < count")]
    InvalidBatch,
    #[error("tool name is not representable by the Flat tool codec")]
    InvalidToolName,
    #[error("tool call id is not representable by the Flat tool codec")]
    InvalidCallId,
    #[error("tool payload exceeds the Flat tool codec limit")]
    PayloadTooLarge,
    #[error("tool preview exceeds the Flat tool codec limit")]
    ToolPreviewTooLarge,
    #[error("structured tool preview resource has no exact Flat field")]
    LossyPreviewResource,
    #[error("structured tool preview changes have no exact Flat field")]
    LossyPreviewChanges,
    #[error("waiting-for-agent tool preview has no exact Flat field")]
    LossyPreviewWaiting,
    #[error("tool output changes have no exact Flat field")]
    LossyToolChanges,
    #[error("tool output receipt cannot be imported as a host receipt")]
    LossyToolReceipt,
    #[error("tool output effects have no exact Flat field")]
    LossyToolEffects,
    #[error("tool output loop control has no exact Flat field")]
    LossyToolControl,
    #[error("tool attachments exceed the Flat content-slot limit")]
    TooManyAttachments,
    #[error("tool image at attachment index {0} is empty")]
    EmptyImage(usize),
    #[error("tool attachment index exceeds SQLite INTEGER")]
    ImageIndexOverflow,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Output {
    pub kind: &'static str,
    pub body: String,
    pub preview: String,
    pub tool_attachments: String,
    pub images: Vec<(i64, Arc<[u8]>)>,
}

#[derive(Serialize)]
struct BatchMember {
    index: usize,
    count: usize,
}

#[derive(Serialize)]
struct ToolBody<'a> {
    call_id: &'a ToolCallId,
    name: &'a str,
    member: BatchMember,
    detail: ToolDetail<'a>,
}

#[derive(Serialize)]
struct ToolDetail<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<ToolDetailResult<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ToolDetailResult<'a> {
    Output { text: &'a str },
    Error { message: &'a str },
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Finished,
    Failed,
}

#[derive(Serialize)]
struct ToolPreviewRow<'a> {
    call_id: &'a ToolCallId,
    name: &'a str,
    preview: &'a str,
    phase: Phase,
}

#[derive(Serialize)]
struct ReasoningBody<'a> {
    text: &'a str,
    elapsed_seconds: u64,
    incomplete: bool,
}

#[derive(Serialize)]
struct ReasoningPreview<'a> {
    preview: &'a str,
    elapsed_seconds: u64,
    incomplete: bool,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AttachmentSlot {
    Text { text: String },
    Image { media_type: String },
}

/// Project one schema-47 [`ItemBody`] into schema-7 Flat row payloads.
///
/// `Ok(None)` is returned only for variants outside reasoning and tools. Tool
/// projection requires `Some((index, count))`; the caller derives that batch
/// from confirmed history boundaries. The returned image indices refer to the
/// original attachment slots. No host receipt is produced.
pub(super) fn project(
    body: &ItemBody,
    batch: Option<(usize, usize)>,
) -> Result<Option<Output>, Error> {
    match body {
        ItemBody::Reasoning {
            text,
            elapsed_seconds,
        } => project_reasoning(text, *elapsed_seconds).map(Some),
        ItemBody::Tool {
            call_id,
            name,
            preview,
            progress,
        } => project_tool(call_id, name, preview, progress, batch).map(Some),
        _ => Ok(None),
    }
}

fn project_reasoning(text: &str, elapsed_seconds: u64) -> Result<Output, Error> {
    if text.len() > MAX_REASONING_BODY_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    let end = text.floor_char_boundary(MAX_REASONING_PREVIEW_BYTES);
    let preview = &text[..end];
    let body = serde_json::to_string(&ReasoningBody {
        text,
        elapsed_seconds,
        incomplete: false,
    })?;
    let preview = serde_json::to_string(&ReasoningPreview {
        preview,
        elapsed_seconds,
        incomplete: false,
    })?;
    Ok(Output {
        kind: "reasoning",
        body,
        preview,
        tool_attachments: "[]".into(),
        images: Vec::new(),
    })
}

fn project_tool<'a>(
    call_id: &'a ToolCallId,
    name: &'a str,
    preview: &'a ToolPreview,
    progress: &'a ToolProgress,
    batch: Option<(usize, usize)>,
) -> Result<Output, Error> {
    let (index, count) = batch.ok_or(Error::InvalidBatch)?;
    if count == 0 || count > MAX_TOOL_BATCH || index >= count {
        return Err(Error::InvalidBatch);
    }
    validate_tool_identity(call_id, name, preview)?;
    if preview.resource.is_some() {
        return Err(Error::LossyPreviewResource);
    }
    if preview.changes.is_some() {
        return Err(Error::LossyPreviewChanges);
    }
    if preview.waiting_for_agent {
        return Err(Error::LossyPreviewWaiting);
    }
    let ToolProgress::Finished { input, result } = progress else {
        return Err(Error::UnfinishedTool);
    };
    if json_bytes(input)? > MAX_TOOL_PAYLOAD_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    let (phase, result, attachments) = match result {
        Ok(output) => {
            validate_output(output)?;
            if output.text.len() > MAX_TOOL_PAYLOAD_BYTES {
                return Err(Error::PayloadTooLarge);
            }
            (
                Phase::Finished,
                ToolDetailResult::Output { text: &output.text },
                output.attachments.as_slice(),
            )
        }
        Err(message) => {
            if message.len() > MAX_TOOL_PAYLOAD_BYTES {
                return Err(Error::PayloadTooLarge);
            }
            (
                Phase::Failed,
                ToolDetailResult::Error { message },
                &[] as &[Content],
            )
        }
    };
    if attachments.len() > MAX_CONTENT_SLOTS {
        return Err(Error::TooManyAttachments);
    }
    let slots = attachments
        .iter()
        .map(|content| match content {
            Content::Text(text) => AttachmentSlot::Text { text: text.clone() },
            Content::Image { media_type, .. } => AttachmentSlot::Image {
                media_type: media_type.clone(),
            },
        })
        .collect::<Vec<_>>();
    let images = attachments
        .iter()
        .enumerate()
        .filter_map(|(index, content)| match content {
            Content::Image { data, .. } => Some((index, data)),
            Content::Text(_) => None,
        })
        .map(|(index, data)| {
            if data.is_empty() {
                return Err(Error::EmptyImage(index));
            }
            let index = i64::try_from(index).map_err(|_| Error::ImageIndexOverflow)?;
            Ok((index, Arc::clone(data)))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let body = serde_json::to_string(&ToolBody {
        call_id,
        name,
        member: BatchMember { index, count },
        detail: ToolDetail {
            input: Some(input),
            result: Some(result),
        },
    })?;
    let preview = serde_json::to_string(&ToolPreviewRow {
        call_id,
        name,
        preview: &preview.description,
        phase,
    })?;
    Ok(Output {
        kind: "tool",
        body,
        preview,
        tool_attachments: serde_json::to_string(&slots)?,
        images,
    })
}

fn validate_tool_identity(
    call_id: &ToolCallId,
    name: &str,
    preview: &ToolPreview,
) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(Error::InvalidToolName);
    }
    if call_id.as_str().is_empty() || call_id.as_str().len() > 96 {
        return Err(Error::InvalidCallId);
    }
    if name
        .len()
        .saturating_add(call_id.as_str().len())
        .saturating_add(preview.description.len())
        > MAX_TOOL_PREVIEW_BYTES
    {
        return Err(Error::ToolPreviewTooLarge);
    }
    Ok(())
}

fn validate_output(output: &ToolOutput) -> Result<(), Error> {
    if output.changes.is_some() {
        return Err(Error::LossyToolChanges);
    }
    if output.receipt.is_some() {
        return Err(Error::LossyToolReceipt);
    }
    if !output.effects.is_empty() {
        return Err(Error::LossyToolEffects);
    }
    if output.control != ash_core::LoopControl::Continue {
        return Err(Error::LossyToolControl);
    }
    Ok(())
}

fn json_bytes(value: &Value) -> Result<usize, Error> {
    let mut bytes = ash_core::ByteCount(0);
    serde_json::to_writer(&mut bytes, value)?;
    Ok(bytes.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{LineChanges, LoopControl, ToolEffect, ToolResource};
    use serde_json::json;

    fn tool(preview: ToolPreview, progress: ToolProgress) -> ItemBody {
        ItemBody::Tool {
            call_id: ToolCallId::from_provider("call_1"),
            name: "read".into(),
            preview: Box::new(preview),
            progress,
        }
    }

    fn finished(result: Result<ToolOutput, String>) -> ToolProgress {
        ToolProgress::Finished {
            input: json!({"path":"/tmp/文件","line":3,"nested":{"keep":[1,true,null]}}),
            result,
        }
    }

    #[test]
    fn projects_finished_tool_with_exact_input_text_preview_phase_and_attachments() {
        let preview = ToolPreview {
            description: "preview 原文".into(),
            ..ToolPreview::default()
        };
        let output = ToolOutput {
            text: "result\n原文".into(),
            attachments: vec![
                Content::Text("first".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: Arc::from([0u8, 128, 255]),
                },
                Content::Text("last".into()),
                Content::Image {
                    media_type: "image/jpeg".into(),
                    data: Arc::from([9u8, 8, 7]),
                },
            ],
            ..ToolOutput::default()
        };
        let body = tool(preview, finished(Ok(output)));

        let output = project(&body, Some((1, 3))).unwrap().unwrap();

        assert_eq!(output.kind, "tool");
        assert_eq!(
            serde_json::from_str::<Value>(&output.body).unwrap(),
            json!({
                "call_id": "call_1",
                "name": "read",
                "member": {"index": 1, "count": 3},
                "detail": {
                    "input": {"path":"/tmp/文件","line":3,"nested":{"keep":[1,true,null]}},
                    "result": {"kind":"output","text":"result\n原文"}
                }
            })
        );
        assert_eq!(
            serde_json::from_str::<Value>(&output.preview).unwrap(),
            json!({"call_id":"call_1","name":"read","preview":"preview 原文","phase":"finished"})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&output.tool_attachments).unwrap(),
            json!([
                {"kind":"text","text":"first"},
                {"kind":"image","media_type":"image/png"},
                {"kind":"text","text":"last"},
                {"kind":"image","media_type":"image/jpeg"}
            ])
        );
        assert_eq!(
            output.images,
            vec![(1, Arc::from([0u8, 128, 255])), (3, Arc::from([9u8, 8, 7]))]
        );
    }

    #[test]
    fn projects_finished_tool_error_with_failed_phase() {
        let body = tool(
            ToolPreview {
                description: "failure".into(),
                ..ToolPreview::default()
            },
            finished(Err("bad 原文".into())),
        );

        let output = project(&body, Some((0, 1))).unwrap().unwrap();

        assert_eq!(
            serde_json::from_str::<Value>(&output.body).unwrap(),
            json!({
                "call_id":"call_1","name":"read","member":{"index":0,"count":1},
                "detail":{"input":{"path":"/tmp/文件","line":3,"nested":{"keep":[1,true,null]}},
                          "result":{"kind":"error","message":"bad 原文"}}
            })
        );
        assert_eq!(
            serde_json::from_str::<Value>(&output.preview).unwrap(),
            json!({"call_id":"call_1","name":"read","preview":"failure","phase":"failed"})
        );
        assert_eq!(output.tool_attachments, "[]");
        assert!(output.images.is_empty());
    }

    #[test]
    fn projects_reasoning_with_exact_text_elapsed_and_bounded_preview() {
        let text = format!("{}中tail", "a".repeat(511));
        let body = ItemBody::Reasoning {
            text: text.clone(),
            elapsed_seconds: 42,
        };

        let output = project(&body, None).unwrap().unwrap();

        assert_eq!(output.kind, "reasoning");
        assert_eq!(
            serde_json::from_str::<Value>(&output.body).unwrap(),
            json!({"text":text,"elapsed_seconds":42,"incomplete":false})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&output.preview).unwrap(),
            json!({"preview":"a".repeat(511),"elapsed_seconds":42,"incomplete":false})
        );
        assert_eq!(output.tool_attachments, "[]");
        assert!(output.images.is_empty());
    }

    #[test]
    fn returns_none_only_for_non_reasoning_and_non_tool_variants() {
        assert!(project(&ItemBody::ContinuationReset, None)
            .unwrap()
            .is_none());
    }

    #[test]
    fn rejects_unfinished_tool_progress() {
        for progress in [
            ToolProgress::Preparing {
                input_text: "{}".into(),
            },
            ToolProgress::Running { input: json!({}) },
        ] {
            let error = project(&tool(ToolPreview::default(), progress), Some((0, 1))).unwrap_err();
            assert!(matches!(error, Error::UnfinishedTool));
        }
    }

    #[test]
    fn rejects_missing_or_invalid_tool_batch() {
        let body = tool(ToolPreview::default(), finished(Ok(ToolOutput::default())));
        for batch in [None, Some((0, 0)), Some((1, 1)), Some((0, 5))] {
            let error = project(&body, batch).unwrap_err();
            assert!(matches!(error, Error::InvalidBatch));
        }
    }

    #[test]
    fn rejects_lossy_structured_tool_preview_fields() {
        let previews = [
            (
                ToolPreview {
                    resource: Some(ToolResource::Url {
                        url: "https://example.invalid".into(),
                    }),
                    ..ToolPreview::default()
                },
                Error::LossyPreviewResource,
            ),
            (
                ToolPreview {
                    changes: Some(LineChanges {
                        additions: 1,
                        deletions: 0,
                    }),
                    ..ToolPreview::default()
                },
                Error::LossyPreviewChanges,
            ),
            (
                ToolPreview {
                    waiting_for_agent: true,
                    ..ToolPreview::default()
                },
                Error::LossyPreviewWaiting,
            ),
        ];
        for (preview, expected) in previews {
            let error = project(
                &tool(preview, finished(Ok(ToolOutput::default()))),
                Some((0, 1)),
            )
            .unwrap_err();
            assert!(matches!(
                (error, expected),
                (Error::LossyPreviewResource, Error::LossyPreviewResource)
                    | (Error::LossyPreviewChanges, Error::LossyPreviewChanges)
                    | (Error::LossyPreviewWaiting, Error::LossyPreviewWaiting)
            ));
        }
    }

    #[test]
    fn rejects_lossy_tool_output_fields() {
        let outputs = [
            (
                ToolOutput {
                    changes: Some(LineChanges {
                        additions: 1,
                        deletions: 0,
                    }),
                    ..ToolOutput::default()
                },
                Error::LossyToolChanges,
            ),
            (
                ToolOutput {
                    receipt: Some(Box::new(ToolResource::Edit {
                        path: "/tmp/file".into(),
                    })),
                    ..ToolOutput::default()
                },
                Error::LossyToolReceipt,
            ),
            (
                ToolOutput {
                    effects: vec![ToolEffect::SkillLoaded {
                        name: "skill".into(),
                        tools: vec![],
                    }],
                    ..ToolOutput::default()
                },
                Error::LossyToolEffects,
            ),
            (
                ToolOutput {
                    control: LoopControl::Yield,
                    ..ToolOutput::default()
                },
                Error::LossyToolControl,
            ),
        ];
        for (output, expected) in outputs {
            let error = project(
                &tool(ToolPreview::default(), finished(Ok(output))),
                Some((0, 1)),
            )
            .unwrap_err();
            assert!(matches!(
                (error, expected),
                (Error::LossyToolChanges, Error::LossyToolChanges)
                    | (Error::LossyToolReceipt, Error::LossyToolReceipt)
                    | (Error::LossyToolEffects, Error::LossyToolEffects)
                    | (Error::LossyToolControl, Error::LossyToolControl)
            ));
        }
    }

    #[test]
    fn rejects_unrepresentable_tool_identity_preview_and_payload_sizes() {
        let mut invalid_name = tool(ToolPreview::default(), finished(Ok(ToolOutput::default())));
        let ItemBody::Tool { name, .. } = &mut invalid_name else {
            unreachable!()
        };
        name.push(' ');
        assert!(matches!(
            project(&invalid_name, Some((0, 1))),
            Err(Error::InvalidToolName)
        ));

        let mut invalid_call = tool(ToolPreview::default(), finished(Ok(ToolOutput::default())));
        let ItemBody::Tool { call_id, .. } = &mut invalid_call else {
            unreachable!()
        };
        *call_id = ToolCallId::from_provider("");
        assert!(matches!(
            project(&invalid_call, Some((0, 1))),
            Err(Error::InvalidCallId)
        ));

        let long_preview = ToolPreview {
            description: "x".repeat(161),
            ..ToolPreview::default()
        };
        assert!(matches!(
            project(
                &tool(long_preview, finished(Ok(ToolOutput::default()))),
                Some((0, 1))
            ),
            Err(Error::ToolPreviewTooLarge)
        ));

        let long_input = ToolProgress::Finished {
            input: json!("x".repeat(MAX_TOOL_PAYLOAD_BYTES)),
            result: Ok(ToolOutput::default()),
        };
        assert!(matches!(
            project(&tool(ToolPreview::default(), long_input), Some((0, 1))),
            Err(Error::PayloadTooLarge)
        ));
    }

    #[test]
    fn rejects_empty_images_and_excess_attachment_slots() {
        let empty_image = ToolOutput {
            attachments: vec![Content::Image {
                media_type: "image/png".into(),
                data: Arc::from([]),
            }],
            ..ToolOutput::default()
        };
        assert!(matches!(
            project(
                &tool(ToolPreview::default(), finished(Ok(empty_image))),
                Some((0, 1))
            ),
            Err(Error::EmptyImage(0))
        ));

        let too_many = ToolOutput {
            attachments: vec![Content::Text("x".into()); MAX_CONTENT_SLOTS + 1],
            ..ToolOutput::default()
        };
        assert!(matches!(
            project(
                &tool(ToolPreview::default(), finished(Ok(too_many))),
                Some((0, 1))
            ),
            Err(Error::TooManyAttachments)
        ));
    }

    #[test]
    fn rejects_reasoning_over_the_target_body_limit() {
        let body = ItemBody::Reasoning {
            text: "x".repeat(MAX_REASONING_BODY_BYTES + 1),
            elapsed_seconds: 1,
        };
        assert!(matches!(project(&body, None), Err(Error::PayloadTooLarge)));
    }
}
