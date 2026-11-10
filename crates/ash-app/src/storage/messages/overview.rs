//! The overview reads counts, cursor identities and directly visible parts, never hidden bodies.
use super::*;
use crate::{MessageOverview, MessagePhase, ProcessCursor, UserReceipt};

pub(super) struct PreparedOverview {
    pub overview: MessageOverview,
    pub bytes: usize,
}

pub(super) fn prepare(
    c: &Connection,
    headers: &[Message],
) -> Result<HashMap<MessageId, PreparedOverview>> {
    let ids = encode(&headers.iter().map(|message| message.id).collect::<Vec<_>>())?;
    let rows = query(
        c,
        r#"SELECT m.id,m.session_id,coalesce(length(CAST(m.result AS BLOB)),0) AS result_bytes,
        (SELECT count(*) FROM message_parts WHERE message_id=m.id AND kind NOT IN ('context_baseline','response_end','continuation_reset')) AS parts,
        (SELECT count(*) FROM message_parts WHERE message_id=m.id AND kind='tool') AS tools,
        EXISTS(SELECT 1 FROM message_parts WHERE message_id=m.id AND kind='image') AS has_image,
        (SELECT id FROM message_parts WHERE message_id=m.id AND kind NOT IN ('context_baseline','response_end','continuation_reset') ORDER BY position DESC LIMIT 1) AS confirmed_through,
        (SELECT id FROM message_parts WHERE message_id=m.id AND kind='text' ORDER BY position DESC LIMIT 1) AS copy_id
        FROM json_each(?1) ids JOIN messages m ON m.id=ids.value"#,
        [&ids],
        |row| {
            let message_id = id(row, "id")?;
            let copy = optional_id(row, "copy_id")?
                .map(|part_id| {
                    Ok::<_, rusqlite::Error>(ProcessCursor {
                        session_id: id(row, "session_id")?,
                        message_id,
                        part_id,
                        confirmed_through: optional_id(row, "confirmed_through")?,
                    })
                })
                .transpose()?;
            let tools = natural(row, "tools")?;
            Ok((
                message_id,
                PreparedOverview {
                    bytes: 1024 + natural(row, "result_bytes")? as usize,
                    overview: MessageOverview {
                        user_receipts: Vec::new(),
                        outside: Vec::new(),
                        process_count: natural(row, "parts")?,
                        tool_count: tools,
                        has_output: tools > 0 || row.get::<_, bool>("has_image")?,
                        copy,
                        phase: MessagePhase::Working,
                    },
                },
            ))
        },
    )?;
    let mut prepared: HashMap<_, _> = rows.into_iter().collect();
    for (message, part, bytes) in query(
        c,
        r#"SELECT p.message_id,p.id,length(CAST(p.payload AS BLOB))+160 AS bytes
        FROM json_each(?1) ids JOIN messages m ON m.id=ids.value JOIN message_parts p ON p.message_id=m.id
        WHERE p.kind NOT IN ('context_baseline','response_end','continuation_reset') AND (m.role='user'
            OR (p.kind='text' AND p.position=(SELECT position FROM message_parts
                WHERE message_id=m.id AND kind NOT IN ('context_baseline','response_end','continuation_reset') ORDER BY position DESC LIMIT 1))
            OR (p.kind='summary' AND p.covered_through IS NULL))
        ORDER BY p.message_id,p.position"#,
        [&ids],
        |row| {
            Ok((
                id::<MessageId>(row, "message_id")?,
                id::<PartId>(row, "id")?,
                natural(row, "bytes")? as usize,
            ))
        },
    )? {
        let prepared = prepared.get_mut(&message).ok_or(AppError::NotFound)?;
        prepared.overview.outside.push(part);
        prepared.overview.process_count -= 1;
        prepared.bytes = prepared.bytes.saturating_add(bytes);
    }
    for (message, count, bytes) in query(
        c,
        r#"SELECT message_id,count(*) AS receipts,sum(bytes) AS bytes FROM (
            SELECT p.message_id,p.id,length(CAST(p.payload AS BLOB))+288+48*count(*) AS bytes
            FROM json_each(?1) ids JOIN message_parts p ON p.message_id=ids.value AND p.kind='received'
            JOIN json_each(p.payload,'$.input_ids') received
            JOIN messages i ON i.id=received.value
            WHERE json_extract(i.input_origin,'$.kind')='user'
            GROUP BY p.message_id,p.id
        ) GROUP BY message_id"#,
        [&ids],
        |row| {
            Ok((
                id::<MessageId>(row, "message_id")?,
                natural(row, "receipts")?,
                natural(row, "bytes")? as usize,
            ))
        },
    )? {
        let prepared = prepared.get_mut(&message).ok_or(AppError::NotFound)?;
        prepared.overview.process_count -= count;
        prepared.bytes = prepared.bytes.saturating_add(bytes);
    }
    for message in headers {
        if message.kind() == ash_core::MessageKind::Compaction {
            prepared
                .get_mut(&message.id)
                .ok_or(AppError::NotFound)?
                .overview
                .phase = MessagePhase::Compacting;
        }
    }
    Ok(prepared)
}

/// Inspect display facts only after the page's message and byte boundaries have been selected.
pub(super) fn finish(
    c: &Connection,
    headers: &[Message],
    prepared: &mut HashMap<MessageId, PreparedOverview>,
) -> Result<()> {
    let ids = encode(&headers.iter().map(|message| message.id).collect::<Vec<_>>())?;
    for (message, part, position, input) in query(
        c,
        r#"SELECT p.message_id,p.id,p.position,i.id AS input_id
        FROM json_each(?1) ids JOIN message_parts p ON p.message_id=ids.value AND p.kind='received'
        JOIN json_each(p.payload,'$.input_ids') received
        JOIN messages i ON i.id=received.value
        WHERE json_extract(i.input_origin,'$.kind')='user'
        ORDER BY p.message_id,p.position,CAST(received.key AS INTEGER)"#,
        [&ids],
        |row| {
            Ok((
                id::<MessageId>(row, "message_id")?,
                id::<PartId>(row, "id")?,
                natural(row, "position")?,
                id::<MessageId>(row, "input_id")?,
            ))
        },
    )? {
        let overview = &mut prepared
            .get_mut(&message)
            .ok_or(AppError::NotFound)?
            .overview;
        if overview
            .user_receipts
            .last()
            .is_none_or(|receipt| receipt.part_id != part)
        {
            overview.outside.push(part);
            overview.user_receipts.push(UserReceipt {
                part_id: part,
                position,
                input_ids: Vec::new(),
            });
        }
        overview
            .user_receipts
            .last_mut()
            .ok_or(AppError::NotFound)?
            .input_ids
            .push(input);
    }
    // Match Rust's Unicode whitespace semantics, without falling back past a blank final Text.
    let whitespace = "\u{9}\u{a}\u{b}\u{c}\u{d} \u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";
    for (message, copyable, last_kind) in query(
        c,
        r#"SELECT m.id,
        (SELECT length(trim(json_extract(payload,'$.text'),?2))>0 FROM message_parts
            WHERE message_id=m.id AND kind='text' ORDER BY position DESC LIMIT 1) AS copyable,
        (SELECT kind FROM message_parts WHERE message_id=m.id AND kind NOT IN ('context_baseline','response_end','continuation_reset','context','received')
            AND CASE WHEN kind IN ('text','reasoning') THEN length(json_extract(payload,'$.text'))>0 ELSE 1 END
            ORDER BY position DESC LIMIT 1) AS last_kind
        FROM json_each(?1) ids JOIN messages m ON m.id=ids.value"#,
        params![ids, whitespace],
        |row| {
            Ok((
                id::<MessageId>(row, "id")?,
                row.get::<_, Option<bool>>("copyable")? == Some(true),
                row.get::<_, Option<String>>("last_kind")?,
            ))
        },
    )? {
        let overview = &mut prepared
            .get_mut(&message)
            .ok_or(AppError::NotFound)?
            .overview;
        if !copyable {
            overview.copy = None;
        }
        overview.has_output |= overview.copy.is_some();
        if overview.phase != MessagePhase::Compacting && last_kind.as_deref() == Some("reasoning") {
            overview.phase = MessagePhase::Thinking;
        }
    }
    Ok(())
}
