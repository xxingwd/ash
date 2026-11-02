//! Message-tree persistence for the atomic Message/Part cutover.
//! Queue activation and cancellation belong to Runtime; these queries never start work.
use super::{db, decode, encode, id, integer, natural, optional_id, query, Result};
use ash_core::{
    AppError, Branch, BranchId, Delivery, FileChange, FileChangeStatus, FileChanges, Input,
    Message, MessageExecution, MessageId, MessageRef, MessageResult, MessageState, Part, PartBody,
    PartId, QueueOrder, SessionId, Usage,
};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(super) const SCHEMA: &str = include_str!("messages.sql");

// Only headers are walked. Payloads (especially images) are loaded in a second batch.
const PATH: &str = r#"
WITH RECURSIVE path(id,parent_id,depth) AS (
    SELECT id,parent_id,depth FROM messages WHERE id=?1 AND session_id=?2 AND depth IS NOT NULL
    UNION ALL
    SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id
    WHERE p.depth>0
)
SELECT m.* FROM path p JOIN messages m ON m.id=p.id ORDER BY p.depth
"#;
// A summary bounds recursion before any covered payload is loaded. Each probe
// uses message_summaries and the covered message's primary key.
const CONTEXT: &str = r#"
WITH RECURSIVE path(id,parent_id,depth,floor) AS (
    SELECT m.id,m.parent_id,m.depth,(
        SELECT covered.depth FROM message_parts s JOIN messages covered ON covered.id=s.covered_through
        WHERE s.message_id=m.id AND s.covered_through IS NOT NULL AND json_extract(s.payload,'$.progress.covered_part') IS NULL
        ORDER BY s.position DESC LIMIT 1
    ) FROM messages m WHERE m.id=?1 AND m.session_id=?2 AND m.depth IS NOT NULL
    UNION ALL
    SELECT m.id,m.parent_id,m.depth,coalesce(p.floor,(
        SELECT covered.depth FROM message_parts s JOIN messages covered ON covered.id=s.covered_through
        WHERE s.message_id=m.id AND s.covered_through IS NOT NULL AND json_extract(s.payload,'$.progress.covered_part') IS NULL
        ORDER BY s.position DESC LIMIT 1
    )) FROM messages m JOIN path p ON m.id=p.parent_id
    WHERE p.depth>coalesce(p.floor,-1)+1
)
SELECT m.*, m.depth>(SELECT provider_floor FROM branches WHERE id=?3) AS provider_valid FROM path p JOIN messages m ON m.id=p.id ORDER BY p.depth
"#;
const QUEUE: &str =
    "SELECT * FROM messages WHERE branch_id=?1 AND delivery_kind='queued' ORDER BY queue_order";
const PARTS: &str = "SELECT p.*
 FROM json_each(?1) ids
 JOIN message_parts p ON p.message_id=ids.value
 ORDER BY p.message_id,p.position";
const IMAGES: &str = "SELECT i.*
 FROM json_each(?1) ids
 JOIN message_parts p ON p.message_id=ids.value
 JOIN part_images i ON i.part_id=p.id
 ORDER BY i.part_id,i.position";
const FILE_CHANGES: &str = "SELECT c.message_id,c.position,c.path,c.previous_path,c.status,c.stats
 FROM json_each(?1) ids
 JOIN message_file_changes c ON c.message_id=ids.value
 ORDER BY c.message_id,c.position";

fn branch_row(row: &Row<'_>) -> rusqlite::Result<Branch> {
    Ok(Branch {
        id: id(row, "id")?,
        session_id: id(row, "session_id")?,
        fork_message_id: optional_id(row, "fork_message_id")?,
        head_message_id: optional_id(row, "head_message_id")?,
    })
}
fn message_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    let session_id = id(row, "session_id")?;
    let state = match (
        row.get::<_, String>("role")?.as_str(),
        row.get::<_, String>("kind")?.as_str(),
    ) {
        ("user", "normal") => MessageState::Input {
            order: QueueOrder(natural(row, "queue_order")?),
            mode: match row.get::<_, String>("input_mode")?.as_str() {
                "active" => ash_core::InputMode::Active,
                "passive" => ash_core::InputMode::Passive,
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
    Ok(Message {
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
        changes: None,
    })
}
fn delivery_row(row: &Row<'_>, session_id: SessionId) -> rusqlite::Result<Delivery> {
    match row.get::<_, String>("delivery_kind")?.as_str() {
        "queued" => Ok(Delivery::Queued),
        "claimed" => Ok(Delivery::Claimed {
            by: id(row, "delivery_by")?,
        }),
        "consumed" => Ok(Delivery::Consumed {
            by: MessageRef {
                session_id,
                message_id: id(row, "delivery_by")?,
                part_id: optional_id(row, "delivery_part")?,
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
    let body = if row.get::<_, String>("kind")? == "context_baseline" {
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
fn restore_body(row: &Row<'_>, content: crate::PartContent) -> rusqlite::Result<PartBody> {
    use crate::{PartContent, ToolProgressView};
    use ash_core::ToolProgress;
    Ok(match content {
        PartContent::Context { update } => PartBody::Context { update },
        PartContent::Received { input_ids } => PartBody::Received { input_ids },
        PartContent::Text { text } => PartBody::Text { text },
        PartContent::Image { media_type, alt } => PartBody::Image {
            media_type,
            alt,
            data: std::sync::Arc::from([]),
        },
        PartContent::Reasoning {
            text,
            elapsed_seconds,
            ..
        } => PartBody::Reasoning {
            text,
            elapsed_seconds,
        },
        PartContent::Summary { progress } => PartBody::Summary { progress },
        PartContent::Tool {
            call_id,
            name,
            progress,
        } => {
            let input: String = row.get("input_payload")?;
            let (preview, progress) = match progress {
                ToolProgressView::Preparing { preview } => (
                    preview,
                    ToolProgress::Preparing {
                        input_text: decode(input)?,
                    },
                ),
                ToolProgressView::Running { preview } => (
                    preview,
                    ToolProgress::Running {
                        input: decode(input)?,
                    },
                ),
                ToolProgressView::Finished { preview, .. } => (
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

/// Project the selected head in SQLite; never restore images or return full payloads.
pub(super) fn head_preview(
    c: &Connection,
    session: SessionId,
) -> Result<Option<crate::StepPreview>> {
    c.query_row(
        r#"SELECT id, CASE kind
          WHEN 'text' THEN json_object('kind',kind,'text',substr(json_extract(payload,'$.text'),1,?2))
          WHEN 'reasoning' THEN json_object('kind',kind,'text',substr(json_extract(payload,'$.text'),1,?2))
          WHEN 'image' THEN json_object('kind',kind,'alt',substr(json_extract(payload,'$.alt'),1,?2))
          WHEN 'summary' THEN json_object('kind',kind,'phase',json_extract(payload,'$.progress.kind'))
          WHEN 'tool' THEN json_object('kind',kind,'name',substr(json_extract(payload,'$.name'),1,?2),
            'phase',CASE WHEN json_extract(payload,'$.progress.kind')='finished'
              AND json_extract(payload,'$.progress.result.success')=0 THEN 'failed'
              ELSE json_extract(payload,'$.progress.kind') END,
            'waiting_for_agent',json(CASE WHEN json_extract(payload,'$.progress.kind')='running'
              AND json_extract(payload,'$.progress.preview.waiting_for_agent')=1 THEN 'true' ELSE 'false' END))
          END AS preview
        FROM message_parts WHERE message_id=(SELECT head_message_id FROM branches
          WHERE id=(SELECT selected_branch_id FROM sessions WHERE id=?1))
        AND kind NOT IN ('context','context_baseline','received') ORDER BY position DESC LIMIT 1"#,
        params![session.to_string(), crate::preview::PREVIEW_CHARS as u32],
        |row| Ok(crate::StepPreview { id: id(row, "id")?, body: decode(row.get("preview")?)? }),
    ).optional().map_err(db)
}

fn load_parts(c: &Connection, mut messages: Vec<Message>) -> Result<Vec<Message>> {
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
    for (id, data) in query(c, IMAGES, [&ids], |row| {
        Ok((
            id::<PartId>(row, "part_id")?,
            row.get::<_, Vec<u8>>("data")?,
        ))
    })? {
        images.entry(id).or_default().push(data.into());
    }
    for (id, mut part) in query(c, PARTS, [&ids], part_row)? {
        super::images::restore(&mut part.body, images.remove(&part.id).unwrap_or_default())?;
        messages[positions[&id]].parts.push(part);
    }
    attach_file_changes(c, &mut messages)?;
    Ok(messages)
}
fn attach_file_changes(c: &Connection, messages: &mut [Message]) -> Result<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let ids = encode(
        &messages
            .iter()
            .map(|message| message.id)
            .collect::<Vec<_>>(),
    )?;
    let mut grouped: HashMap<MessageId, Vec<FileChange>> = HashMap::new();
    for (id, change) in query(c, FILE_CHANGES, [&ids], file_change_row)? {
        grouped.entry(id).or_default().push(change);
    }
    for message in messages.iter_mut() {
        let Some(files) = grouped.remove(&message.id) else {
            continue;
        };
        if matches!(message.state, MessageState::Assistant { .. }) {
            message.changes = FileChanges::summarize(files, crate::file_changes::FILE_LIST_LIMIT);
        }
    }
    Ok(())
}
fn file_change_row(row: &Row<'_>) -> rusqlite::Result<(MessageId, FileChange)> {
    let status = match row.get::<_, String>("status")?.as_str() {
        "added" => FileChangeStatus::Added,
        "deleted" => FileChangeStatus::Deleted,
        "modified" => FileChangeStatus::Modified,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok((
        id(row, "message_id")?,
        FileChange {
            path: row.get("path")?,
            previous_path: row.get("previous_path")?,
            status,
            stats: decode(row.get("stats")?)?,
        },
    ))
}
pub(super) fn branch(c: &Connection, id: BranchId) -> Result<Branch> {
    c.query_row(
        "SELECT * FROM branches WHERE id=?1",
        [id.to_string()],
        branch_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
fn message_header(c: &Connection, id: MessageId) -> Result<Message> {
    c.query_row(
        "SELECT * FROM messages WHERE id=?1",
        [id.to_string()],
        message_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
pub(super) fn message(c: &Connection, id: MessageId) -> Result<Message> {
    load_parts(c, vec![message_header(c, id)?])?
        .pop()
        .ok_or_else(|| AppError::NotFound.into())
}

pub(super) fn confirmed_text(
    c: &Connection,
    message: MessageId,
    parts: &[PartId],
) -> Result<Vec<(PartId, String)>> {
    query(
        c,
        "SELECT p.id,json_extract(p.payload,'$.text') AS text
        FROM message_parts p
        JOIN messages m ON m.id=p.message_id
        WHERE p.message_id=?1 AND m.role='assistant' AND p.kind='text'
            AND p.id IN (SELECT value FROM json_each(?2))
        ORDER BY p.position",
        params![message.to_string(), encode(&parts)?],
        |row| Ok((id(row, "id")?, row.get("text")?)),
    )
}

/// Load only public columns after the caller has selected and budgeted headers.
fn public_messages(
    c: &Connection,
    mut headers: Vec<Message>,
) -> Result<Vec<std::sync::Arc<crate::MessageView>>> {
    attach_file_changes(c, &mut headers)?;
    let ids = encode(&headers.iter().map(|message| message.id).collect::<Vec<_>>())?;
    let mut parts: HashMap<MessageId, Vec<crate::PartView>> = HashMap::new();
    for (message_id, part) in query(c,
        "SELECT p.id,p.message_id,p.payload FROM json_each(?1) ids JOIN message_parts p ON p.message_id=ids.value WHERE p.kind!='context_baseline' ORDER BY p.message_id,p.position",
        [&ids], |row| Ok((id::<MessageId>(row,"message_id")?, crate::PartView {
            id: id(row,"id")?, durability: crate::PartDurability::Confirmed,
            body: decode(row.get("payload")?)?,
        })))? {
        parts.entry(message_id).or_default().push(part);
    }
    Ok(headers
        .iter()
        .map(|message| {
            std::sync::Arc::new(crate::MessageView::with_parts(
                message,
                parts.remove(&message.id).unwrap_or_default(),
            ))
        })
        .collect())
}

fn public_size(c: &Connection, message: MessageId) -> Result<usize> {
    c.query_row(
        "SELECT public_bytes FROM messages WHERE id=?1",
        [message.to_string()],
        |row| natural(row, "public_bytes").map(|size| size as usize),
    )
    .map_err(db)
}

fn page_count(c: &Connection, headers: &[Message], limit: usize) -> Result<usize> {
    let ids = encode(&headers.iter().map(|message| message.id).collect::<Vec<_>>())?;
    let sizes: HashMap<MessageId, usize> = query(
        c,
        "SELECT id,public_bytes FROM messages WHERE id IN (SELECT value FROM json_each(?1))",
        [&ids],
        |row| Ok((id(row, "id")?, natural(row, "public_bytes")? as usize)),
    )?
    .into_iter()
    .collect();
    let mut bytes = 0usize;
    let mut count = 0;
    for message in headers.iter().take(limit) {
        let size = sizes[&message.id];
        if count == 0 && size > crate::MESSAGE_BYTES {
            return Err(AppError::MessageTooLarge {
                message_id: message.id,
            }
            .into());
        }
        if size > crate::MESSAGE_BYTES || bytes.saturating_add(size) > crate::PAGE_BYTES {
            break;
        }
        bytes += size;
        count += 1;
    }
    Ok(count)
}

pub(super) fn public_message(
    c: &Connection,
    session: SessionId,
    message_id: MessageId,
) -> Result<std::sync::Arc<crate::MessageView>> {
    let message = message_header(c, message_id)?;
    if message.session_id != session {
        return Err(AppError::Forbidden.into());
    }
    if public_size(c, message_id)? > crate::MESSAGE_BYTES {
        return Err(AppError::MessageTooLarge { message_id }.into());
    }
    public_messages(c, vec![message])?
        .pop()
        .ok_or_else(|| AppError::NotFound.into())
}

/// The recursive LIMIT stops ancestor traversal before any off-page payload is read.
pub(super) fn history_page(
    c: &Connection,
    session: SessionId,
    branch_id: BranchId,
    position: crate::HistoryPosition,
    limit: crate::HistoryLimit,
) -> Result<crate::HistoryPage> {
    use crate::HistoryPosition;
    let (selected, _) = selected(c, session)?;
    if selected != branch_id {
        return Err(AppError::Conflict.into());
    }
    let branch = branch(c, branch_id)?;
    let head = branch.head_message_id;
    let requested = match position {
        HistoryPosition::Latest => None,
        HistoryPosition::Before { message_id }
        | HistoryPosition::Anchor { message_id }
        | HistoryPosition::After { message_id } => Some(message_id),
    };
    if let Some(message_id) = requested {
        if !is_ancestor(c, session, head, message_id)? {
            return Err(AppError::Conflict.into());
        }
    }
    let forward = matches!(position, HistoryPosition::After { .. });
    let start = match position {
        HistoryPosition::Latest | HistoryPosition::After { .. } => head,
        HistoryPosition::Before { message_id } => message_header(c, message_id)?.parent_id,
        HistoryPosition::Anchor { message_id } => Some(message_id),
    };
    let mut headers = if let Some(start) = start {
        if let HistoryPosition::After { message_id } = position {
            // Walk headers only to establish the selected successor path. Never read siblings.
            query(c, "WITH RECURSIVE path(id,parent_id,depth) AS (
                SELECT id,parent_id,depth FROM messages WHERE id=?1 AND session_id=?2
                UNION ALL SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id
                WHERE p.depth>(SELECT depth+1 FROM messages WHERE id=?3)
            ) SELECT m.* FROM path p JOIN messages m ON m.id=p.id WHERE p.depth>(SELECT depth FROM messages WHERE id=?3) ORDER BY p.depth LIMIT ?4",
                params![start.to_string(),session.to_string(),message_id.to_string(),limit.get() as u32 + 1], message_row)?
        } else {
            query(c, "WITH RECURSIVE path(id,parent_id,depth) AS (
                SELECT id,parent_id,depth FROM messages WHERE id=?1 AND session_id=?2
                UNION ALL SELECT m.id,m.parent_id,m.depth FROM messages m JOIN path p ON m.id=p.parent_id
                LIMIT ?3
            ) SELECT m.* FROM path p JOIN messages m ON m.id=p.id ORDER BY p.depth DESC",
                params![start.to_string(),session.to_string(),limit.get() as u32 + 1], message_row)?
        }
    } else {
        Vec::new()
    };
    let count = page_count(c, &headers, limit.get())?;
    let more = headers.len() > count;
    headers.truncate(count);
    if !forward {
        headers.reverse();
    }
    let before = headers
        .first()
        .and_then(|message| message.parent_id.map(|_| message.id));
    let after = if forward {
        more.then(|| headers.last().map(|m| m.id)).flatten()
    } else {
        headers
            .last()
            .and_then(|message| (Some(message.id) != head).then_some(message.id))
    };
    let start_depth = match headers.first() {
        Some(message) => c
            .query_row(
                "SELECT depth FROM messages WHERE id=?1",
                [message.id.to_string()],
                |row| natural(row, "depth"),
            )
            .map_err(db)?,
        None => 0,
    };
    Ok(crate::HistoryPage {
        start_depth,
        branch_id,
        path_head: head,
        before,
        after,
        messages: public_messages(c, headers)?,
    })
}

pub(super) fn tool_input(
    c: &Connection,
    session: SessionId,
    message: MessageId,
    part: PartId,
) -> Result<serde_json::Value> {
    if message_header(c, message)?.session_id != session {
        return Err(AppError::Forbidden.into());
    }
    let (kind, size): (String, Option<i64>) = c.query_row("SELECT kind,length(CAST(input_payload AS BLOB)) FROM message_parts WHERE id=?1 AND message_id=?2", params![part.to_string(),message.to_string()], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(db)?.ok_or(AppError::NotFound)?;
    if kind != "tool" {
        return Err(AppError::Conflict.into());
    }
    if size.is_some_and(|n| n > crate::MESSAGE_BYTES as i64) {
        return Err(AppError::PayloadTooLarge.into());
    }
    c.query_row(
        "SELECT input_payload FROM message_parts WHERE id=?1 AND message_id=?2",
        params![part.to_string(), message.to_string()],
        |r| decode(r.get(0)?),
    )
    .map_err(db)
}

pub(super) fn tool_result(
    c: &Connection,
    session: SessionId,
    message: MessageId,
    part: PartId,
) -> Result<crate::ToolResultResponse> {
    let owner = message_header(c, message)?;
    if owner.session_id != session {
        return Err(AppError::Forbidden.into());
    }
    let size:Option<i64>=c.query_row("SELECT length(CAST(result_payload AS BLOB)) FROM message_parts WHERE id=?1 AND message_id=?2",params![part.to_string(),message.to_string()],|row|row.get(0)).optional().map_err(db)?.ok_or(AppError::NotFound)?;
    if size.is_some_and(|size| size > crate::MESSAGE_BYTES as i64) {
        return Err(AppError::PayloadTooLarge.into());
    }
    let (kind, result): (String, Option<String>) = c
        .query_row(
            "SELECT kind,result_payload FROM message_parts WHERE id=?1 AND message_id=?2",
            params![part.to_string(), message.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if kind != "tool" {
        return Err(AppError::Conflict.into());
    }
    let Some(result) = result else {
        return Ok(crate::ToolResultResponse::NotReady);
    };
    Ok(crate::ToolResultResponse::Available {
        part_id: part,
        durability: crate::PartDurability::Confirmed,
        content: std::sync::Arc::new(decode(result).map_err(db)?),
    })
}

pub(super) fn attachment(
    c: &Connection,
    session: SessionId,
    message: MessageId,
    part: PartId,
    position: u32,
) -> Result<crate::Attachment> {
    if message_header(c, message)?.session_id != session {
        return Err(AppError::Forbidden.into());
    }
    let size:i64=c.query_row("SELECT length(i.data) FROM part_images i JOIN message_parts p ON p.id=i.part_id WHERE p.message_id=?1 AND p.id=?2 AND i.position=?3",params![message.to_string(),part.to_string(),position],|row|row.get(0)).optional().map_err(db)?.ok_or(AppError::NotFound)?;
    if size > 16 * 1024 * 1024 {
        return Err(AppError::PayloadTooLarge.into());
    }
    c.query_row("SELECT i.media_type,i.data FROM part_images i JOIN message_parts p ON p.id=i.part_id WHERE p.message_id=?1 AND p.id=?2 AND i.position=?3 AND length(i.data)<=16777216",
        params![message.to_string(),part.to_string(),position],|row|Ok(crate::Attachment { media_type:row.get(0)?,data:row.get::<_,Vec<u8>>(1)?.into() }))
        .optional().map_err(db)?.ok_or_else(||AppError::NotFound.into())
}

pub(super) fn queue_page(
    c: &Connection,
    session: SessionId,
    branch_id: BranchId,
    after: Option<QueueOrder>,
) -> Result<crate::QueuePage> {
    if selected(c, session)?.0 != branch_id {
        return Err(AppError::Conflict.into());
    }
    let mut headers = query(c,"SELECT * FROM messages WHERE branch_id=?1 AND delivery_kind='queued' AND queue_order>?2 ORDER BY queue_order LIMIT ?3",
        params![branch_id.to_string(),integer(after.map_or(0,|order|order.0))?,crate::HISTORY_LIMIT as u32 + 1],message_row)?;
    let count = page_count(c, &headers, crate::HISTORY_LIMIT)?;
    let more = headers.len() > count;
    headers.truncate(count);
    let next = if more {
        headers.last().and_then(Message::queue_order)
    } else {
        None
    };
    Ok(crate::QueuePage {
        branch_id,
        after,
        messages: public_messages(c, headers)?,
        next,
    })
}

pub(super) fn communication_page(
    c: &Connection,
    root: SessionId,
    before: Option<MessageId>,
) -> Result<crate::CommunicationPage> {
    let edge: i64 = match before {
        Some(message) => c.query_row("SELECT m.rowid FROM messages m JOIN sessions s ON s.id=m.session_id WHERE m.id=?1 AND s.root_id=?2 AND m.source IS NOT NULL",
            params![message.to_string(),root.to_string()],|row|row.get(0)).optional().map_err(db)?.ok_or(AppError::Conflict)?,
        None => i64::MAX,
    };
    let mut entries = query(c,"SELECT m.*,(
        SELECT substr(json_extract(p.payload,'$.text'),1,160) FROM message_parts p
        WHERE p.message_id=m.id AND p.kind='text' ORDER BY p.position LIMIT 1
    ) AS preview FROM messages m JOIN sessions s ON s.id=m.session_id WHERE s.root_id=?1 AND m.source IS NOT NULL AND m.rowid<?2 ORDER BY m.rowid DESC LIMIT ?3",
        params![root.to_string(),edge,crate::HISTORY_LIMIT as u32 + 1],|row| {
            let message = message_row(row)?;
            Ok(crate::CommunicationPreview {
                id:message.id, session_id:message.session_id, source:decode(row.get("source")?)?,
                delivery:delivery_row(row,message.session_id)?,created_at:message.created_at,
                text:row.get::<_,Option<String>>("preview")?.unwrap_or_default(),
            })
        })?;
    let more = entries.len() > crate::HISTORY_LIMIT;
    entries.truncate(crate::HISTORY_LIMIT);
    let before = more.then(|| entries.last().map(|entry| entry.id)).flatten();
    entries.reverse();
    Ok(crate::CommunicationPage { entries, before })
}
fn selected(c: &Connection, session: SessionId) -> Result<(BranchId, u64)> {
    c.query_row(
        "SELECT selected_branch_id,revision FROM sessions WHERE id=?1",
        [session.to_string()],
        |r| Ok((id(r, "selected_branch_id")?, natural(r, "revision")?)),
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}
fn ensure_idle(c: &Connection, session: SessionId) -> Result<()> {
    let active: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id=?1 AND execution_kind='running')",
            [session.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    Ok(())
}
pub(super) fn revise(c: &Connection, session: SessionId) -> Result<()> {
    c.execute(
        "UPDATE sessions SET revision=revision+1 WHERE id=?1",
        [session.to_string()],
    )
    .map_err(db)?;
    Ok(())
}
fn record_activity(c: &Connection, session: SessionId, at: &str) -> Result<()> {
    c.execute(
        "UPDATE sessions SET revision=revision+1,updated_at=max(updated_at,?2) WHERE id=?1",
        params![session.to_string(), at],
    )
    .map_err(db)?;
    Ok(())
}
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BranchRequest {
    Root,
    Fork {
        after: Option<MessageId>,
    },
    Regenerate {
        assistant: MessageId,
        input: MessageId,
    },
    Edit {
        user: MessageId,
    },
}
fn replay_branch(
    c: &Connection,
    session: SessionId,
    new_id: BranchId,
    request: &BranchRequest,
) -> Result<Option<Branch>> {
    let existing = c
        .query_row(
            "SELECT * FROM branches WHERE id=?1",
            [new_id.to_string()],
            |r| Ok((branch_row(r)?, decode::<BranchRequest>(r.get("request")?)?)),
        )
        .optional()
        .map_err(db)?;
    existing
        .map(|(branch, stored)| {
            if branch.session_id != session || stored != *request {
                return Err(AppError::Conflict.into());
            }
            Ok(branch)
        })
        .transpose()
}
fn insert_branch(c: &Connection, value: &Branch, request: &BranchRequest) -> Result<()> {
    c.execute(
        "INSERT INTO branches(id,session_id,fork_message_id,head_message_id,request) VALUES(?1,?2,?3,?4,?5)",
        params![
            value.id.to_string(),
            value.session_id.to_string(),
            value.fork_message_id.map(|v| v.to_string()),
            value.head_message_id.map(|v| v.to_string()),
            encode(request)?
        ],
    )
    .map_err(db)?;
    Ok(())
}
pub(super) fn create_root(c: &Connection, value: &Branch) -> Result<()> {
    if value.fork_message_id.is_some() || value.head_message_id.is_some() {
        return Err(AppError::Conflict.into());
    }
    insert_branch(c, value, &BranchRequest::Root)
}
fn is_ancestor(
    c: &Connection,
    session: SessionId,
    head: Option<MessageId>,
    target: MessageId,
) -> Result<bool> {
    let Some(head) = head else { return Ok(false) };
    let depth: Option<i64> = c
        .query_row(
            "SELECT depth FROM messages WHERE id=?1 AND session_id=?2 AND depth IS NOT NULL",
            params![target.to_string(), session.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?;
    let Some(depth) = depth else { return Ok(false) };
    // A depth match is only a bound. The ID on that exact parent path must match.
    c.query_row(
        "WITH RECURSIVE path(id, parent_id, depth) AS ( SELECT id,
         parent_id, depth
         FROM messages
         WHERE id=?1
         AND session_id=?2
         AND depth>=?3 UNION ALL SELECT m.id, m.parent_id, m.depth
         FROM messages m
         JOIN path p ON m.id=p.parent_id
         WHERE p.depth>?3 ) SELECT EXISTS(SELECT 1
         FROM path
         WHERE id=?4)",
        params![
            head.to_string(),
            session.to_string(),
            depth,
            target.to_string()
        ],
        |r| r.get(0),
    )
    .map_err(db)
}

/// Runtime must first cancel and join the old execution; the transaction rejects races.
/// Repeating a completed request never resets its cursor or selects it again.
pub(super) fn fork(
    c: &mut Connection,
    session: SessionId,
    new_id: BranchId,
    after: Option<MessageId>,
    revision: u64,
) -> Result<Branch> {
    let tx = c.transaction().map_err(db)?;
    let value = fork_in(
        &tx,
        session,
        new_id,
        after,
        revision,
        &BranchRequest::Fork { after },
    )?;
    tx.commit().map_err(db)?;
    Ok(value)
}
fn fork_in(
    c: &Connection,
    session: SessionId,
    new_id: BranchId,
    after: Option<MessageId>,
    revision: u64,
    request: &BranchRequest,
) -> Result<Branch> {
    if let Some(existing) = replay_branch(c, session, new_id, request)? {
        return Ok(existing);
    }
    let (current, actual_revision) = selected(c, session)?;
    if revision != actual_revision {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(c, session)?;
    let source = branch(c, current)?;
    if let Some(target) = after {
        if !is_ancestor(c, session, source.head_message_id, target)? {
            return Err(AppError::Conflict.into());
        }
    }
    let value = Branch {
        id: new_id,
        session_id: session,
        fork_message_id: after,
        head_message_id: after,
    };
    insert_branch(c, &value, request)?;
    c.execute(
        "UPDATE sessions SET selected_branch_id=?1,revision=revision+1 WHERE id=?2",
        params![new_id.to_string(), session.to_string()],
    )
    .map_err(db)?;
    Ok(value)
}
fn regeneration_trigger(output: &Message) -> Result<&MessageRef> {
    if !matches!(output.state, MessageState::Assistant { .. }) {
        return Err(AppError::Conflict.into());
    }
    output
        .reply_to
        .as_ref()
        .ok_or_else(|| AppError::Conflict.into())
}
fn edit_anchor(c: &Connection, input: &Message) -> Result<Message> {
    if !matches!(input.origin(), Some(ash_core::InputOrigin::User)) {
        return Err(AppError::Conflict.into());
    }
    match input.delivery() {
        Some(Delivery::Claimed { .. }) => Ok(input.clone()),
        Some(Delivery::Consumed { by }) => {
            let execution = message_header(c, by.message_id)?;
            let anchor = message_header(c, regeneration_trigger(&execution)?.message_id)?;
            if execution.session_id != input.session_id || anchor.session_id != input.session_id {
                return Err(AppError::Conflict.into());
            }
            Ok(anchor)
        }
        _ => Err(AppError::Conflict.into()),
    }
}
fn regeneration_input(c: &Connection, output: &Message) -> Result<Message> {
    let user = message(c, regeneration_trigger(output)?.message_id)?;
    if user.session_id != output.session_id
        || user.delivery() != Some(&Delivery::Claimed { by: output.id })
        || !matches!(user.origin(), Some(ash_core::InputOrigin::User))
    {
        return Err(AppError::Conflict.into());
    }
    Ok(user)
}

/// Fork before the original input, then enqueue a new input in the same transaction.
/// The original assistant identity is part of the immutable request fingerprint.
pub(super) fn regenerate(
    c: &mut Connection,
    assistant: MessageId,
    new_branch: BranchId,
    new_input: MessageId,
    revision: u64,
    at: String,
) -> Result<(Branch, Enqueued)> {
    let tx = c.transaction().map_err(db)?;
    let output = message_header(&tx, assistant)?;
    let user = regeneration_input(&tx, &output)?;
    let request = BranchRequest::Regenerate {
        assistant,
        input: new_input,
    };
    if replay_branch(&tx, output.session_id, new_branch, &request)?.is_none() {
        let (selected, _) = selected(&tx, output.session_id)?;
        let source = branch(&tx, selected)?;
        if !is_ancestor(&tx, output.session_id, source.head_message_id, assistant)? {
            return Err(AppError::Conflict.into());
        }
    }
    let value = fork_in(
        &tx,
        output.session_id,
        new_branch,
        user.parent_id,
        revision,
        &request,
    )?;
    let submitted = enqueue_in(
        &tx,
        Submission {
            mode: ash_core::InputMode::Active,
            id: new_input,
            branch_id: new_branch,
            input: user.input_content(),
            reply_to: user.reply_to,
            origin: ash_core::InputOrigin::User,
            created_at: at,
        },
    )?;
    tx.commit().map_err(db)?;
    Ok((value, submitted))
}
/// Editing sent input preserves history and returns a draft without enqueueing it.
pub(super) fn edit(
    c: &mut Connection,
    user_id: MessageId,
    new_branch: BranchId,
    revision: u64,
) -> Result<(Branch, Input)> {
    let tx = c.transaction().map_err(db)?;
    let user = message(&tx, user_id)?;
    let anchor = edit_anchor(&tx, &user)?;
    let request = BranchRequest::Edit { user: user_id };
    if replay_branch(&tx, user.session_id, new_branch, &request)?.is_none() {
        let (selected, _) = selected(&tx, user.session_id)?;
        let source = branch(&tx, selected)?;
        if !is_ancestor(&tx, user.session_id, source.head_message_id, anchor.id)? {
            return Err(AppError::Conflict.into());
        }
    }
    let value = fork_in(
        &tx,
        user.session_id,
        new_branch,
        anchor.parent_id,
        revision,
        &request,
    )?;
    tx.commit().map_err(db)?;
    Ok((value, user.input_content()))
}
pub(super) fn select(
    c: &mut Connection,
    session: SessionId,
    target: BranchId,
    revision: u64,
) -> Result<Branch> {
    let tx = c.transaction().map_err(db)?;
    let value = branch(&tx, target)?;
    if value.session_id != session {
        return Err(AppError::Conflict.into());
    }
    let (current, actual) = selected(&tx, session)?;
    if current == target {
        return Ok(value);
    }
    if revision != actual {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(&tx, session)?;
    tx.execute(
        "UPDATE sessions SET selected_branch_id=?1,revision=revision+1 WHERE id=?2",
        params![target.to_string(), session.to_string()],
    )
    .map_err(db)?;
    tx.commit().map_err(db)?;
    Ok(value)
}
pub(super) fn history(c: &Connection, branch_id: BranchId) -> Result<Vec<Message>> {
    let value = branch(c, branch_id)?;
    let Some(head) = value.head_message_id else {
        return Ok(Vec::new());
    };
    load_parts(
        c,
        query(
            c,
            PATH,
            params![head.to_string(), value.session_id.to_string()],
            message_row,
        )?,
    )
}
/// The model sees the selected parent path after the latest summary coverage.
/// Inherited provider signatures are invalidated in this projection, never in storage.
pub(super) fn context(c: &Connection, branch_id: BranchId) -> Result<Vec<Message>> {
    let branch = branch(c, branch_id)?;
    let Some(head) = branch.head_message_id else {
        return Ok(Vec::new());
    };
    let headers = query(
        c,
        CONTEXT,
        params![
            head.to_string(),
            branch.session_id.to_string(),
            branch_id.to_string()
        ],
        |r| Ok((message_row(r)?, r.get::<_, bool>("provider_valid")?)),
    )?;
    let validity = headers.iter().map(|(_, valid)| *valid).collect::<Vec<_>>();
    let mut messages = load_parts(c, headers.into_iter().map(|(m, _)| m).collect())?;
    let mut before_summary = false;
    for (message, valid) in messages.iter_mut().zip(validity).rev() {
        for part in message.parts.iter_mut().rev() {
            before_summary |= part.summary().is_some();
            if before_summary || !valid || message.branch_id != branch_id {
                part.provider = None;
            }
        }
    }
    Ok(messages)
}
#[cfg(test)]
pub(super) fn pending(c: &Connection, branch_id: BranchId) -> Result<Vec<Message>> {
    load_parts(c, query(c, QUEUE, [branch_id.to_string()], message_row)?)
}

pub(super) struct Submission {
    pub mode: ash_core::InputMode,
    pub id: MessageId,
    pub branch_id: BranchId,
    pub input: Input,
    pub reply_to: Option<MessageRef>,
    pub origin: ash_core::InputOrigin,
    pub created_at: String,
}
pub(super) struct Enqueued {
    pub message: Message,
    pub inserted: bool,
}
#[cfg(test)]
pub(super) fn enqueue(c: &mut Connection, submission: Submission) -> Result<Enqueued> {
    let tx = c.transaction().map_err(db)?;
    let value = enqueue_in(&tx, submission)?;
    tx.commit().map_err(db)?;
    Ok(value)
}
pub(super) fn enqueue_in(c: &Transaction<'_>, submission: Submission) -> Result<Enqueued> {
    let value = branch(c, submission.branch_id)?;
    if let Some(existing) = c
        .query_row(
            "SELECT * FROM messages WHERE id=?1",
            [submission.id.to_string()],
            message_row,
        )
        .optional()
        .map_err(db)?
    {
        let existing = load_parts(c, vec![existing])?
            .pop()
            .ok_or(AppError::NotFound)?;
        return if existing.branch_id == submission.branch_id
            && matches!(existing.state, MessageState::Input { .. })
            && existing.input_mode() == Some(submission.mode)
            && existing.input_content() == submission.input
            && existing.reply_to == submission.reply_to
            && existing.origin() == Some(&submission.origin)
        {
            Ok(Enqueued {
                message: existing,
                inserted: false,
            })
        } else {
            Err(AppError::Conflict.into())
        };
    }
    if selected(c, value.session_id)?.0 != value.id {
        return Err(AppError::Conflict.into());
    }
    let order = c
        .query_row(
            "UPDATE branches SET next_queue=next_queue+1 WHERE id=?1 RETURNING next_queue-1",
            [value.id.to_string()],
            |r| natural(r, "next_queue-1"),
        )
        .map_err(db)?;
    let mut input = Message::input(
        submission.id,
        value.session_id,
        value.id,
        submission.input,
        QueueOrder(order),
        submission.created_at,
    );
    if let MessageState::Input { mode, origin, .. } = &mut input.state {
        *mode = submission.mode;
        *origin = submission.origin;
    }
    input.reply_to = submission.reply_to;
    insert_message(c, &input, None)?;
    record_activity(c, value.session_id, &input.created_at)?;
    Ok(Enqueued {
        message: input,
        inserted: true,
    })
}
/// Persist a complete message without changing its domain state. Content must be
/// inserted while writable, then delivery or execution is restored in this transaction.
fn insert_message(c: &Transaction<'_>, m: &Message, depth: Option<i64>) -> Result<()> {
    insert_writable(c, m, depth)?;
    seal_copied(c, m)
}
fn insert_writable(c: &Transaction<'_>, m: &Message, depth: Option<i64>) -> Result<()> {
    m.validate()?;
    let (role, kind, order, execution) = match &m.state {
        MessageState::Input { order, .. } => ("user", "normal", Some(integer(order.0)?), None),
        MessageState::Assistant { execution } => ("assistant", "normal", None, Some(execution)),
        MessageState::Compaction { execution } => ("system", "compaction", None, Some(execution)),
    };
    let started = execution.map(|execution| match execution {
        MessageExecution::Running { started_at, .. }
        | MessageExecution::Finished { started_at, .. } => started_at,
    });
    let usage = execution.map(MessageExecution::usage).unwrap_or_default();
    c.execute(
        "INSERT INTO messages( id, session_id, branch_id, parent_id,
         depth, role, kind, reply_to, source, queue_order, delivery_kind,
         execution_kind, started_at, created_at, input_tokens, output_tokens, generation_ms, input_mode, input_origin )
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
         ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            m.id.to_string(),
            m.session_id.to_string(),
            m.branch_id.to_string(),
            execution.and(m.parent_id).map(|v| v.to_string()),
            execution.and(depth),
            role,
            kind,
            m.reply_to.as_ref().map(encode).transpose()?,
            m.source().map(encode).transpose()?,
            order,
            order.map(|_| "queued"),
            started.map(|_| "running"),
            started,
            m.created_at,
            integer(usage.input_tokens)?,
            integer(usage.output_tokens)?,
            integer(usage.generation_ms)?,
            match m.input_mode() { Some(ash_core::InputMode::Passive) => "passive", _ => "active" },
            m.origin().map(encode).transpose()?
        ],
    )
    .map_err(db)?;
    insert_parts(c, m.id, 0, &m.parts)?;
    match &m.state {
        MessageState::Input { delivery, .. } => match delivery {
            Delivery::Queued => {}
            Delivery::Claimed { by } => {
                c.execute(
                    "UPDATE messages SET parent_id=?1,depth=?2,delivery_kind='claimed',delivery_by=?3 WHERE id=?4",
                    params![m.parent_id.map(|id| id.to_string()), depth, by.to_string(), m.id.to_string()],
                )
                .map_err(db)?;
            }
            Delivery::Consumed { by } => {
                c.execute(
                    "UPDATE messages SET delivery_kind='consumed',delivery_by=?1,delivery_part=?2 WHERE id=?3",
                    params![by.message_id.to_string(), by.part_id.map(|id| id.to_string()), m.id.to_string()],
                )
                .map_err(db)?;
            }
            Delivery::Withdrawn { at } => {
                c.execute(
                    "UPDATE messages SET delivery_kind='withdrawn',delivery_at=?1 WHERE id=?2",
                    params![at, m.id.to_string()],
                )
                .map_err(db)?;
            }
        },
        MessageState::Assistant { .. } | MessageState::Compaction { .. } => {}
    }
    Ok(())
}
fn seal_copied(c: &Connection, m: &Message) -> Result<()> {
    match &m.state {
        MessageState::Assistant { execution } | MessageState::Compaction { execution } => {
            if let MessageExecution::Finished {
                finished_at,
                result,
                usage,
                ..
            } = execution
            {
                seal_execution(c, m.id, finished_at, result, *usage)?;
            }
        }
        MessageState::Input { .. } => {}
    }
    Ok(())
}
fn copy_file_change_rows(c: &Connection, ids: &[(MessageId, MessageId)]) -> Result<()> {
    let mut statement = c
        .prepare_cached(
            "INSERT INTO message_file_changes(message_id, position, path, previous_path,
             status, stats, patch)
             SELECT ?1, position, path, previous_path, status, stats, patch
             FROM message_file_changes WHERE message_id=?2",
        )
        .map_err(db)?;
    for (source, destination) in ids {
        statement
            .execute(params![destination.to_string(), source.to_string()])
            .map_err(db)?;
    }
    Ok(())
}
fn insert_parts(c: &Connection, message: MessageId, start: usize, parts: &[Part]) -> Result<()> {
    let mut statement = c
        .prepare_cached(
            "INSERT INTO message_parts(id, message_id, position, kind,
             payload, provider, covered_through, result_payload, input_payload)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .map_err(db)?;
    let mut image_statement = c
        .prepare_cached(
            "INSERT INTO part_images(part_id,position,data,media_type) VALUES(?1,?2,?3,?4)",
        )
        .map_err(db)?;
    for (i, part) in parts.iter().enumerate() {
        let body = &part.body;
        let payload = match crate::PartContent::new(body, crate::PartDurability::Confirmed) {
            Some(content) => encode(&content)?,
            None => encode(body)?,
        };
        let (input, result) = match body {
            PartBody::Tool { progress, .. } => match progress {
                ash_core::ToolProgress::Preparing { input_text } => {
                    (Some(encode(input_text)?), None)
                }
                ash_core::ToolProgress::Running { input } => (Some(encode(input)?), None),
                ash_core::ToolProgress::Finished { input, result } => (
                    Some(encode(input)?),
                    Some(encode(&crate::tool_result::metadata(result))?),
                ),
            },
            _ => (None, None),
        };
        let (kind, coverage) = match body {
            PartBody::Context { .. } => ("context", None),
            PartBody::Received { .. } => ("received", None),
            PartBody::ContextBaseline { .. } => ("context_baseline", None),
            PartBody::Text { .. } => ("text", None),
            PartBody::Reasoning { .. } => ("reasoning", None),
            PartBody::Tool { .. } => ("tool", None),
            PartBody::Image { .. } => ("image", None),
            PartBody::Summary { .. } => ("summary", part.summary().map(|(_, coverage)| coverage)),
        };
        statement
            .execute(params![
                part.id.to_string(),
                message.to_string(),
                integer((start + i) as u64)?,
                kind,
                payload,
                part.provider.as_ref().map(encode).transpose()?,
                coverage.map(|v| v.to_string()),
                result,
                input
            ])
            .map_err(db)?;
        if kind != "context_baseline" {
            c.execute(
                "UPDATE messages SET public_bytes=public_bytes+?1 WHERE id=?2",
                params![integer(payload.len() as u64 + 160)?, message.to_string()],
            )
            .map_err(db)?;
        }
        for (position, (media_type, data)) in crate::read_model::images(body).enumerate() {
            image_statement
                .execute(params![
                    part.id.to_string(),
                    integer(position as u64)?,
                    data.as_ref(),
                    media_type
                ])
                .map_err(db)?;
        }
    }
    Ok(())
}
/// Runtime only starts an idle session; execution-local reservations cannot overlap its queue.
#[cfg(test)]
pub(super) fn claim_head(
    c: &mut Connection,
    branch: BranchId,
    assistant: MessageId,
    started: String,
) -> Result<Option<(Message, Message)>> {
    claim_authorized(
        c,
        branch,
        assistant,
        started,
        super::StartPermission::Resume,
    )
}
pub(super) fn claim_authorized(
    c: &mut Connection,
    branch_id: BranchId,
    assistant_id: MessageId,
    started: String,
    permission: super::StartPermission,
) -> Result<Option<(Message, Message)>> {
    let tx = c.transaction().map_err(db)?;
    let mut value = branch(&tx, branch_id)?;
    if selected(&tx, value.session_id)?.0 != branch_id {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(&tx, value.session_id)?;
    if matches!(permission, super::StartPermission::Active) && !tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE branch_id=?1 AND delivery_kind='queued' AND input_mode='active')", [branch_id.to_string()], |row| row.get::<_, bool>(0)).map_err(db)? { return Ok(None); }
    let head = tx
        .query_row(
            &format!("{QUEUE} LIMIT 1"),
            [branch_id.to_string()],
            message_row,
        )
        .optional()
        .map_err(db)?;
    let Some(head) = head else { return Ok(None) };
    let mut input = load_parts(&tx, vec![head])?
        .pop()
        .ok_or(AppError::NotFound)?;
    let depth = match value.head_message_id {
        None => 0,
        Some(id) => tx
            .query_row(
                "SELECT depth+1 FROM messages WHERE id=?1",
                [id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db)?,
    };
    let assistant = value.claim(&mut input, assistant_id, started)?;
    // The delivery reference is deferred until its assistant is inserted below.
    tx.execute(
        "UPDATE messages SET parent_id=?1,depth=?2,delivery_kind='claimed',delivery_by=?3 WHERE id=?4",
        params![
            input.parent_id.map(|v| v.to_string()),
            depth,
            assistant.id.to_string(),
            input.id.to_string()
        ],
    )
    .map_err(db)?;
    insert_message(&tx, &assistant, Some(depth + 1))?;
    tx.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![assistant.id.to_string(), branch_id.to_string()],
    )
    .map_err(db)?;
    revise(&tx, value.session_id)?;
    tx.commit().map_err(db)?;
    Ok(Some((input, assistant)))
}
pub(super) fn withdraw(c: &mut Connection, id: MessageId, at: String) -> Result<Message> {
    let tx = c.transaction().map_err(db)?;
    let mut input = message(&tx, id)?;
    input.withdraw(at)?;
    let Some(Delivery::Withdrawn { at }) = &input.delivery() else {
        return Err(AppError::Conflict.into());
    };
    tx.execute(
        "UPDATE messages SET delivery_kind='withdrawn',delivery_at=?1 WHERE id=?2",
        params![at, id.to_string()],
    )
    .map_err(db)?;
    revise(&tx, input.session_id)?;
    tx.commit().map_err(db)?;
    Ok(input)
}
pub(super) struct Consumption {
    pub input: MessageId,
    pub part: PartId,
}
/// Confirmed output, consumed Agent inputs and usage are one durability boundary.
pub(super) fn confirm_batch(
    c: &mut Connection,
    id: MessageId,
    parts: std::sync::Arc<[Part]>,
    usage: Usage,
    consumed: &[Consumption],
) -> Result<std::sync::Arc<[Part]>> {
    let tx = c.transaction().map_err(db)?;
    let value = message_header(&tx, id)?;
    if !value.is_running()
        || !usage.covers(value.usage())
        || parts.iter().any(|part| !part.is_confirmable())
    {
        return Err(AppError::Conflict.into());
    }
    for part in parts.iter() {
        if let PartBody::Summary {
            progress:
                ash_core::SummaryProgress::Finished {
                    covered_through,
                    covered_part,
                    ..
                },
        } = &part.body
        {
            let valid = match covered_part {
                Some(part) if *covered_through == id => tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM message_parts WHERE id=?1 AND message_id=?2)",
                        params![part.to_string(), id.to_string()],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(db)?,
                Some(_) => false,
                None => is_ancestor(&tx, value.session_id, value.parent_id, *covered_through)?,
            };
            if !valid {
                return Err(AppError::Conflict.into());
            }
        }
    }
    let start = tx
        .query_row(
            "SELECT coalesce(max(position)+1,0) AS position FROM message_parts WHERE message_id=?1",
            [id.to_string()],
            |row| natural(row, "position"),
        )
        .map_err(db)? as usize;
    insert_parts(&tx, id, start, &parts)?;
    let receipts = parts
        .iter()
        .flat_map(|part| match &part.body {
            PartBody::Received { input_ids } => input_ids
                .iter()
                .map(|id| (part.id, *id))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect::<Vec<_>>();
    if receipts.len() != consumed.len()
        || receipts
            .iter()
            .zip(consumed)
            .any(|((part, input), item)| *part != item.part || *input != item.input)
    {
        return Err(AppError::Conflict.into());
    }
    let mut previous = None;
    for item in consumed {
        let mut input = message_header(&tx, item.input)?;
        let order = input.queue_order().ok_or(AppError::Conflict)?;
        if input.session_id != value.session_id
            || input.branch_id != value.branch_id
            || previous.is_some_and(|prior| prior >= order)
        {
            return Err(AppError::Conflict.into());
        }
        previous = Some(order);
        input.consume(value.reference(Some(item.part)))?;
        tx.execute(
            "UPDATE messages SET delivery_kind='consumed',delivery_by=?1,delivery_part=?2 WHERE id=?3",
            params![id.to_string(), item.part.to_string(), input.id.to_string()],
        ).map_err(db)?;
    }
    tx.execute(
        "UPDATE messages SET input_tokens=?1,output_tokens=?2,generation_ms=?3 WHERE id=?4",
        params![
            integer(usage.input_tokens)?,
            integer(usage.output_tokens)?,
            integer(usage.generation_ms)?,
            id.to_string()
        ],
    )
    .map_err(db)?;
    revise(&tx, value.session_id)?;
    tx.commit().map_err(db)?;
    Ok(parts)
}
#[cfg(test)]
pub(super) fn confirm(
    c: &mut Connection,
    id: MessageId,
    parts: Vec<Part>,
    usage: Usage,
    consumed: &[Consumption],
) -> Result<Message> {
    confirm_batch(c, id, parts.into(), usage, consumed)?;
    message(c, id)
}

pub(super) fn inbox(c: &Connection, branch: BranchId) -> Result<Vec<Message>> {
    let headers = query(
        c,
        r#"
        SELECT m.*, (SELECT coalesce(sum(?2 + CASE p.kind
            WHEN 'text' THEN length(CAST(json_extract(p.payload,'$.text') AS BLOB))
            WHEN 'image' THEN length(CAST(json_extract(p.payload,'$.media_type') AS BLOB))
                + (SELECT length(data) FROM part_images WHERE part_id=p.id AND position=0)
            END),0) FROM message_parts p WHERE p.message_id=m.id) AS input_bytes
        FROM messages m WHERE branch_id=?1 AND delivery_kind='queued' ORDER BY queue_order LIMIT 32
    "#,
        params![
            branch.to_string(),
            std::mem::size_of::<ash_core::Content>() as i64
        ],
        |row| Ok((message_row(row)?, natural(row, "input_bytes")?)),
    )?;
    let mut bytes = 0u64;
    let headers = headers
        .into_iter()
        .take_while(|(_, size)| {
            bytes = bytes.saturating_add(*size);
            bytes <= ash_core::MAX_INPUT_BYTES as u64
        })
        .map(|(message, _)| message)
        .collect();
    load_parts(c, headers)
}

pub(super) fn input_messages(c: &Connection, ids: Vec<MessageId>) -> Result<Vec<Message>> {
    let headers = query(
        c,
        "SELECT * FROM messages WHERE id IN (SELECT value FROM json_each(?1))",
        [encode(&ids)?],
        message_row,
    )?;
    if headers.len() != ids.len() {
        return Err(AppError::NotFound.into());
    }
    load_parts(c, headers)
}

pub(super) fn finish_header(
    c: &mut Connection,
    id: MessageId,
    result: MessageResult,
    at: String,
    usage: Usage,
    changes: &[crate::file_changes::StoredFileChange],
) -> Result<(Message, Option<Message>)> {
    let tx = c.transaction().map_err(db)?;
    let mut value = message_header(&tx, id)?;
    let at = match value.execution() {
        Some(MessageExecution::Running { started_at, .. }) if at < *started_at => {
            started_at.clone()
        }
        _ => at,
    };
    value.finish(result.clone(), at.clone(), usage)?;
    insert_file_changes(&tx, id, changes)?;
    value.changes = crate::file_changes::summarize(changes);
    tx.execute(
        "UPDATE messages SET public_bytes=public_bytes+?1 WHERE id=?2",
        params![
            integer(encode(&value.changes)?.len() as u64)?,
            id.to_string()
        ],
    )
    .map_err(db)?;
    seal_execution(&tx, id, &at, &result, usage)?;
    record_activity(&tx, value.session_id, &at)?;
    let notification = super::requests::finish_in(&tx, &value)?;
    tx.commit().map_err(db)?;
    Ok((value, notification))
}
#[cfg(test)]
pub(super) fn finish(
    c: &mut Connection,
    id: MessageId,
    result: MessageResult,
    at: String,
    usage: Usage,
    changes: &[crate::file_changes::StoredFileChange],
) -> Result<Message> {
    finish_header(c, id, result, at, usage, changes)?;
    message(c, id)
}

fn insert_file_changes(
    c: &Connection,
    id: MessageId,
    changes: &[crate::file_changes::StoredFileChange],
) -> Result<()> {
    let mut statement = c
        .prepare_cached(
            "INSERT INTO message_file_changes(message_id, position, path, previous_path,
             status, stats, patch)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(db)?;
    for (position, change) in changes.iter().enumerate() {
        let crate::file_changes::StoredFileChange { summary, patch } = change;
        statement
            .execute(params![
                id.to_string(),
                integer(position as u64)?,
                summary.path,
                summary.previous_path,
                status_name(summary.status),
                encode(&summary.stats)?,
                patch
            ])
            .map_err(db)?;
    }
    Ok(())
}
fn status_name(status: FileChangeStatus) -> &'static str {
    match status {
        FileChangeStatus::Added => "added",
        FileChangeStatus::Deleted => "deleted",
        FileChangeStatus::Modified => "modified",
    }
}
pub(super) fn file_change_patch(
    c: &Connection,
    session_id: SessionId,
    id: MessageId,
    position: u32,
) -> Result<Option<String>> {
    if message_header(c, id)?.session_id != session_id {
        return Err(AppError::Forbidden.into());
    }
    c.query_row(
        "SELECT patch FROM message_file_changes WHERE message_id=?1 AND position=?2",
        params![id.to_string(), position],
        |row| row.get(0),
    )
    .optional()
    .map_err(db)
    .map(Option::flatten)
}
fn seal_execution(
    c: &Connection,
    id: MessageId,
    at: &str,
    result: &MessageResult,
    usage: Usage,
) -> Result<()> {
    let result = encode(result)?;
    c.execute(
        "UPDATE messages
         SET execution_kind='finished', finished_at=?1, result=?2,
         input_tokens=?3, output_tokens=?4, generation_ms=?5, public_bytes=public_bytes+?7
         WHERE id=?6",
        params![
            at,
            result,
            integer(usage.input_tokens)?,
            integer(usage.output_tokens)?,
            integer(usage.generation_ms)?,
            id.to_string(),
            integer(result.len() as u64)?
        ],
    )
    .map_err(db)?;
    Ok(())
}
pub(super) fn recover(c: &mut Connection, at: &str) -> Result<usize> {
    let tx = c.transaction().map_err(db)?;
    let running = query(
        &tx,
        "SELECT id FROM messages WHERE execution_kind='running'",
        [],
        |row| id::<MessageId>(row, "id"),
    )?;
    tx.execute(
        "UPDATE sessions AS s
         SET revision=s.revision+1,updated_at=max(s.updated_at,m.started_at,?1)
         FROM messages AS m
         WHERE m.session_id=s.id AND m.execution_kind='running'",
        [at],
    )
    .map_err(db)?;
    let count = tx
        .execute(
            "UPDATE messages
             SET execution_kind='finished',finished_at=max(started_at,?1),
             result=?2
             WHERE execution_kind='running'",
            params![at, encode(&MessageResult::Interrupted)?],
        )
        .map_err(db)?;
    for id in running {
        super::requests::finish_in(&tx, &message(&tx, id)?)?;
    }
    tx.commit().map_err(db)?;
    Ok(count)
}

#[cfg(test)]
mod tests;

pub(super) fn branches(c: &Connection, session: SessionId) -> Result<Vec<Branch>> {
    query(
        c,
        "SELECT * FROM branches WHERE session_id=?1 ORDER BY rowid",
        [session.to_string()],
        branch_row,
    )
}
#[cfg(test)]
pub(super) fn communications(
    c: &Connection,
    root: SessionId,
) -> Result<Vec<std::sync::Arc<Message>>> {
    Ok(load_parts(
        c,
        query(
            c,
            "SELECT m.*
             FROM messages m
             JOIN sessions s ON s.id=m.session_id
             WHERE s.root_id=?1
             AND m.source IS NOT NULL
             ORDER BY m.rowid",
            [root.to_string()],
            message_row,
        )?,
    )?
    .into_iter()
    .map(std::sync::Arc::new)
    .collect())
}
pub(super) fn compact(c: &mut Connection, branch_id: BranchId) -> Result<Message> {
    let tx = c.transaction().map_err(db)?;
    let branch = branch(&tx, branch_id)?;
    if selected(&tx, branch.session_id)?.0 != branch_id {
        return Err(AppError::Conflict.into());
    }
    ensure_idle(&tx, branch.session_id)?;
    let depth = branch
        .head_message_id
        .map(|id| {
            tx.query_row(
                "SELECT depth+1 FROM messages WHERE id=?1",
                [id.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db)
        })
        .transpose()?
        .unwrap_or(0);
    let value = Message::compaction(MessageId::new(), &branch, super::now());
    insert_message(&tx, &value, Some(depth))?;
    tx.execute(
        "UPDATE branches SET head_message_id=?1 WHERE id=?2",
        params![value.id.to_string(), branch_id.to_string()],
    )
    .map_err(db)?;
    revise(&tx, branch.session_id)?;
    tx.commit().map_err(db)?;
    Ok(value)
}

pub(super) fn copy(c: &mut Connection, source: SessionId, destination: SessionId) -> Result<()> {
    let tx = c.transaction().map_err(db)?;
    let origin = crate::Origin { session_id: source };
    match super::get_session(&tx, destination) {
        Ok(existing) => {
            return if existing.origin.as_ref() == Some(&origin) {
                Ok(())
            } else {
                Err(AppError::Conflict.into())
            }
        }
        Err(ash_core::AshError::App(AppError::NotFound)) => {}
        Err(error) => return Err(error),
    }
    ensure_idle(&tx, source)?;
    let session = super::get_session(&tx, source)?;
    let headers = query(
        &tx,
        "SELECT * FROM messages WHERE session_id=?1 ORDER BY depth,id",
        [source.to_string()],
        message_row,
    )?;
    let depths = query(
        &tx,
        "SELECT depth FROM messages WHERE session_id=?1 ORDER BY depth,id",
        [source.to_string()],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    let copied = crate::copy::history(
        source,
        destination,
        branches(&tx, source)?,
        load_parts(&tx, headers)?,
    );
    let crate::copy::CopiedHistory {
        branches,
        messages,
        branch_ids: ids,
        message_ids,
    } = copied;
    tx.execute(
        "INSERT INTO sessions(id, project_id, root_id,
         selected_branch_id, name, title, config, origin, created_at, updated_at)
         VALUES(?1, ?2, ?1, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            destination.to_string(),
            session.project_id.to_string(),
            ids[&session.selected_branch_id].to_string(),
            session.name,
            session.title,
            encode(&session.config)?,
            encode(&origin)?,
            super::now(),
        ],
    )
    .map_err(db)?;
    for b in &branches {
        create_root(&tx, &Branch::root(b.id, destination))?;
    }
    // Parent depths order immediate references; delivery references are deferred to commit.
    // Seal each execution before the next insert: a session can have only one running message.
    let source_by_copy = message_ids
        .iter()
        .map(|(source, destination)| (*destination, *source))
        .collect::<std::collections::HashMap<_, _>>();
    for (message, depth) in messages.iter().zip(depths) {
        insert_writable(&tx, message, depth)?;
        if let Some(source_id) = source_by_copy.get(&message.id) {
            copy_file_change_rows(&tx, &[(*source_id, message.id)])?;
        }
        tx.execute(
            "UPDATE messages SET public_bytes=public_bytes+?1 WHERE id=?2",
            params![
                integer(encode(&message.changes)?.len() as u64)?,
                message.id.to_string()
            ],
        )
        .map_err(db)?;
        seal_copied(&tx, message)?;
    }
    for b in &branches {
        tx.execute(
            "UPDATE branches
             SET fork_message_id=?1, head_message_id=?2,
             next_queue=(SELECT coalesce(max(queue_order), 0)+1
             FROM messages
             WHERE branch_id=?3)
             WHERE id=?3",
            params![
                b.fork_message_id.map(|id| id.to_string()),
                b.head_message_id.map(|id| id.to_string()),
                b.id.to_string()
            ],
        )
        .map_err(db)?;
    }
    tx.commit().map_err(db)
}

/// Validate before cancellation. A replay is observation, never another switch.
pub(super) fn prepare_branch(
    c: &Connection,
    session: SessionId,
    action: &crate::domain::BranchAction,
    revision: u64,
) -> Result<crate::domain::BranchPreparation> {
    use crate::domain::{BranchAction, BranchPreparation};
    let request = match action {
        BranchAction::Fork { after, .. } => BranchRequest::Fork { after: *after },
        BranchAction::Regenerate {
            assistant, input, ..
        } => BranchRequest::Regenerate {
            assistant: *assistant,
            input: *input,
        },
        BranchAction::Edit { user, .. } => BranchRequest::Edit { user: *user },
        BranchAction::Select { branch_id } => {
            if branch(c, *branch_id)?.session_id != session {
                return Err(AppError::Conflict.into());
            }
            if selected(c, session)?.0 == *branch_id {
                return Ok(BranchPreparation::Replay);
            }
            if selected(c, session)?.1 != revision {
                return Err(AppError::Conflict.into());
            }
            return Ok(BranchPreparation::Apply);
        }
    };
    if replay_branch(c, session, action.branch_id(), &request)?.is_some() {
        return Ok(BranchPreparation::Replay);
    }
    let (current, actual) = selected(c, session)?;
    if actual != revision {
        return Err(AppError::Conflict.into());
    }
    let head = branch(c, current)?.head_message_id;
    let target = match action {
        BranchAction::Fork { after, .. } => *after,
        BranchAction::Regenerate { assistant, .. } => {
            let output = message_header(c, *assistant)?;
            regeneration_input(c, &output)?;
            Some(*assistant)
        }
        BranchAction::Edit { user, .. } => {
            let input = message_header(c, *user)?;
            Some(edit_anchor(c, &input)?.id)
        }
        BranchAction::Select { .. } => None,
    };
    if let Some(target) = target {
        if !is_ancestor(c, session, head, target)? {
            return Err(AppError::Conflict.into());
        }
    }
    Ok(BranchPreparation::Apply)
}
