//! Schema 27 decoders used exclusively by the stopped-directory migrator.
use super::{db, decode, encode, id, natural, optional_id, query, Result};
use crate::legacy::{Branch, Delivery, Message, MessageExecution, MessageState};
use crate::legacy::{Part, PartBody};
use ash_core::{Content, ToolProgress};
use ash_core::{MessageId, PartId, QueueOrder, SessionId, Usage};
use rusqlite::{params, Connection, Row};
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc};

// Schema27 persisted JSON shapes, independent of online read models.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LegacyContent {
    Received {
        input_ids: Vec<MessageId>,
    },
    Text {
        text: String,
    },
    Image {
        media_type: String,
        alt: Option<String>,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
        #[serde(rename = "finished")]
        _finished: bool,
    },
    Tool {
        call_id: ash_core::ToolCallId,
        name: String,
        progress: LegacyToolProgress,
    },
    Summary {
        progress: crate::legacy::SummaryProgress,
    },
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LegacyToolProgress {
    Preparing {
        preview: ash_core::ToolPreview,
    },
    Running {
        preview: ash_core::ToolPreview,
    },
    Finished {
        preview: ash_core::ToolPreview,
        #[serde(rename = "result")]
        _result: LegacyToolSummary,
    },
}
#[derive(Deserialize)]
struct LegacyToolSummary {
    #[serde(rename = "success")]
    _success: bool,
}

const PARTS: &str = "SELECT p.*
 FROM json_each(?1) ids
 JOIN message_parts p ON p.message_id=ids.value
 WHERE (?2 IS NULL OR p.position<=?2)
 ORDER BY p.message_id,p.position";
const IMAGES: &str = "SELECT i.*
 FROM json_each(?1) ids
 JOIN message_parts p ON p.message_id=ids.value
 JOIN part_images i ON i.part_id=p.id
 WHERE (?2 IS NULL OR p.position<=?2)
 ORDER BY i.part_id,i.position";
fn branch_row(row: &Row<'_>) -> rusqlite::Result<Branch> {
    Ok(Branch {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        fork_message_id: optional_id(row, "fork_message_id")?,
        head_message_id: optional_id(row, "head_message_id")?,
    })
}
struct StoredMessage {
    message: Message,
}

fn stored_message_row(row: &Row<'_>) -> rusqlite::Result<StoredMessage> {
    let session_id = id(row, "session_id")?;
    let state = match (
        row.get::<_, String>("role")?.as_str(),
        row.get::<_, String>("kind")?.as_str(),
    ) {
        ("user", "normal") => MessageState::Input {
            order: QueueOrder(natural(row, "queue_order")?),
            mode: match row.get::<_, String>("input_mode")?.as_str() {
                "steer" => ash_core::InputMode::Steer,
                "followup" => ash_core::InputMode::Followup,
                "inject" => ash_core::InputMode::Inject,
                _ => return Err(rusqlite::Error::InvalidQuery),
            },
            origin: decode(row.get("input_origin")?)?,
            delivery: delivery_row(row, session_id)?,
        },
        ("assistant", "normal") => MessageState::Assistant {
            execution: execution_row(row)?,
        },
        ("system", "compaction") => MessageState::Compaction {
            execution: execution_row(row)?,
        },
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(StoredMessage {
        message: Message {
            id: id(row, "id")?,
            session_id,
            branch_id: id(row, "branch_id")?,
            parent_id: optional_id(row, "parent_id")?,
            parts: Vec::new(),
            state,
            reply_to: row
                .get::<_, Option<String>>("reply_to")?
                .map(decode)
                .transpose()?,
            created_at: row.get("created_at")?,
        },
    })
}
fn delivery_row(row: &Row<'_>, session_id: SessionId) -> rusqlite::Result<Delivery> {
    match row.get::<_, String>("delivery_kind")?.as_str() {
        "queued" => Ok(Delivery::Queued),
        "claimed" => Ok(Delivery::Claimed {
            by: id(row, "delivery_by")?,
        }),
        "consumed" => Ok(Delivery::Consumed {
            by: crate::legacy::PartRef {
                session_id,
                message_id: id(row, "delivery_by")?,
                part_id: id(row, "delivery_part")?,
            },
        }),
        "withdrawn" => Ok(Delivery::Withdrawn {
            at: row.get("delivery_at")?,
        }),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}
fn execution_row(row: &Row<'_>) -> rusqlite::Result<MessageExecution> {
    let usage = Usage {
        input_tokens: natural(row, "input_tokens")?,
        output_tokens: natural(row, "output_tokens")?,
        generation_ms: natural(row, "generation_ms")?,
    };
    match row.get::<_, String>("execution_kind")?.as_str() {
        "running" => Ok(MessageExecution::Running {
            started_at: row.get("started_at")?,
            usage,
        }),
        "finished" => Ok(MessageExecution::Finished {
            started_at: row.get("started_at")?,
            finished_at: row.get("finished_at")?,
            result: decode(row.get("result")?)?,
            usage,
        }),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}
fn part_row(row: &Row<'_>) -> rusqlite::Result<(MessageId, Part)> {
    let payload: String = row.get("payload")?;
    let body = if matches!(
        row.get::<_, String>("kind")?.as_str(),
        "context" | "context_baseline" | "response_end" | "continuation_reset"
    ) {
        decode(payload)?
    } else {
        restore_body(row, decode(payload)?)?
    };
    Ok((
        id(row, "message_id")?,
        Part {
            id: id(row, "id")?,
            body,
            provider: row
                .get::<_, Option<String>>("provider")?
                .map(decode)
                .transpose()?,
        },
    ))
}
fn restore_body(row: &Row<'_>, content: LegacyContent) -> rusqlite::Result<PartBody> {
    use ash_core::ToolProgress;
    Ok(match content {
        LegacyContent::Received { input_ids } => PartBody::Received { input_ids },
        LegacyContent::Text { text } => PartBody::Text { text },
        LegacyContent::Image { media_type, alt } => PartBody::Image {
            media_type,
            alt,
            data: std::sync::Arc::from([]),
        },
        LegacyContent::Reasoning {
            text,
            elapsed_seconds,
            ..
        } => PartBody::Reasoning {
            text,
            elapsed_seconds,
        },
        LegacyContent::Summary { progress } => PartBody::Summary { progress },
        LegacyContent::Tool {
            call_id,
            name,
            progress,
        } => {
            let input: String = row.get("input_payload")?;
            let (preview, progress) = match progress {
                LegacyToolProgress::Preparing { preview } => (
                    preview,
                    ToolProgress::Preparing {
                        input_text: decode(input)?,
                    },
                ),
                LegacyToolProgress::Running { preview } => (
                    preview,
                    ToolProgress::Running {
                        input: decode(input)?,
                    },
                ),
                LegacyToolProgress::Finished { preview, .. } => (
                    preview,
                    ToolProgress::Finished {
                        input: decode(input)?,
                        result: decode(row.get("result_payload")?)?,
                    },
                ),
            };
            PartBody::Tool {
                call_id,
                name,
                preview: preview.into(),
                progress,
            }
        }
    })
}

pub(super) fn inspect_messages(c: &Connection) -> Result<Vec<Message>> {
    let headers = query(c, "SELECT * FROM messages ORDER BY rowid", [], |row| {
        Ok(stored_message_row(row)?.message)
    })?;
    load_parts(c, headers)
}

fn load_parts(c: &Connection, messages: Vec<Message>) -> Result<Vec<Message>> {
    load_parts_through(c, messages, None)
}

/// Bound payload and image reads before decoding, including private tool results.
fn load_parts_through(
    c: &Connection,
    mut messages: Vec<Message>,
    through: Option<i64>,
) -> Result<Vec<Message>> {
    if messages.is_empty() {
        return Ok(messages);
    }
    let positions: HashMap<_, _> = messages
        .iter()
        .enumerate()
        .map(|(i, m)| (m.id, i))
        .collect();
    let ids = encode(&messages.iter().map(|m| m.id).collect::<Vec<_>>())?;
    let mut images: HashMap<PartId, Vec<std::sync::Arc<[u8]>>> = HashMap::new();
    for (id, data) in query(c, IMAGES, params![&ids, through], |row| {
        Ok((
            id::<PartId>(row, "part_id")?,
            row.get::<_, Vec<u8>>("data")?,
        ))
    })? {
        images.entry(id).or_default().push(data.into());
    }
    for (id, mut part) in query(c, PARTS, params![&ids, through], part_row)? {
        restore_images(&mut part.body, images.remove(&part.id).unwrap_or_default())?;
        messages[positions[&id]].parts.push(part);
    }
    Ok(messages)
}
pub(super) fn branches(c: &Connection, session: SessionId) -> Result<Vec<Branch>> {
    query(
        c,
        "SELECT * FROM branches WHERE session_id=?1 ORDER BY rowid",
        [session.to_string()],
        branch_row,
    )
}
fn goal_record(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<crate::GoalRecord<crate::legacy::MessageRef>> {
    Ok(crate::GoalRecord {
        session_id: id(row, "session_id")?,
        revision: natural(row, "revision")?,
        goal: row
            .get::<_, Option<String>>("goal")?
            .map(decode)
            .transpose()?,
        updated_by: row
            .get::<_, Option<String>>("updated_by")?
            .map(decode)
            .transpose()?,
    })
}

pub(super) fn inspect_goals(
    c: &Connection,
) -> Result<Vec<crate::GoalRecord<crate::legacy::MessageRef>>> {
    query(
        c,
        "SELECT * FROM goals ORDER BY session_id",
        [],
        goal_record,
    )
}

pub(super) fn inspect_operations(
    c: &Connection,
) -> Result<Vec<crate::operation_migration::SourceOperation>> {
    query(
        c,
        "SELECT * FROM host_operations ORDER BY owner_session,operation_id",
        [],
        |row| {
            // Reject ignored JSON fields instead of silently dropping part of the retry identity.
            let request_json: serde_json::Value = decode(row.get("request")?)?;
            let receipt_json: serde_json::Value = decode(row.get("receipt")?)?;
            let request: crate::operations::HostOperation<
                crate::legacy::MessageRef,
                ash_core::MessageId,
            > = serde_json::from_value(request_json.clone())
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let receipt: crate::operation_migration::SourceReceipt =
                serde_json::from_value(receipt_json.clone())
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if serde_json::to_value(&request).map_err(|_| rusqlite::Error::InvalidQuery)?
                != request_json
                || serde_json::to_value(&receipt).map_err(|_| rusqlite::Error::InvalidQuery)?
                    != receipt_json
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(crate::operation_migration::SourceOperation {
                owner_session: id(row, "owner_session")?,
                operation_id: crate::OperationId(id(row, "operation_id")?),
                request,
                receipt,
            })
        },
    )
}

fn images(body: &mut PartBody) -> impl Iterator<Item = &mut Arc<[u8]>> {
    let (image, output) = match body {
        PartBody::Image { data, .. } => (Some(data), None),
        PartBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => (None, Some(output)),
        _ => (None, None),
    };
    image
        .into_iter()
        .chain(output.into_iter().flat_map(|output| {
            output
                .attachments
                .iter_mut()
                .filter_map(|content| match content {
                    Content::Image { data, .. } => Some(data),
                    Content::Text(_) => None,
                })
        }))
}

fn restore_images(body: &mut PartBody, bytes: Vec<Arc<[u8]>>) -> Result<()> {
    let mut bytes = bytes.into_iter();
    for data in images(body) {
        *data = bytes.next().ok_or_else(|| db("missing Part image"))?;
    }
    if bytes.next().is_some() {
        return Err(db("unexpected Part image"));
    }
    Ok(())
}
