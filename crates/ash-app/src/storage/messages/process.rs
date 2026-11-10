//! Keyset selection and byte budgeting happen before public payloads are loaded.
use super::*;
use crate::{
    PartDurability, PartMetadata, PartView, ProcessCursor, ProcessPage, ProcessPosition,
    ProcessRange,
};

pub(in crate::storage) fn process_page(
    c: &Connection,
    session: SessionId,
    message: MessageId,
    position: ProcessPosition,
    temporary: &[PartMetadata],
) -> Result<ProcessPage> {
    let owner = c
        .query_row(
            "SELECT session_id FROM messages WHERE id=?1",
            [message.to_string()],
            |row| id::<SessionId>(row, "session_id"),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if owner != session {
        return Err(AppError::Forbidden.into());
    }
    let confirmed = c.query_row(
        "SELECT id,position FROM message_parts WHERE message_id=?1 AND kind NOT IN ('context_baseline','response_end','continuation_reset') ORDER BY position DESC LIMIT 1",
        [message.to_string()],
        |row| Ok((id::<PartId>(row, "id")?, natural(row, "position")?)),
    ).optional().map_err(db)?;
    let cursor_position = match &position {
        ProcessPosition::Latest => None,
        ProcessPosition::Before { cursor }
        | ProcessPosition::Anchor { cursor }
        | ProcessPosition::After { cursor } => {
            if cursor.session_id != session || cursor.message_id != message {
                return Err(AppError::Conflict.into());
            }
            if let Some(boundary) = cursor.confirmed_through {
                part_position(c, message, boundary, false)?.ok_or(AppError::Conflict)?;
            }
            Some(
                temporary
                    .iter()
                    .find(|part| part.id == cursor.part_id)
                    .map(|part| part.position)
                    .or(part_position(c, message, cursor.part_id, true)?)
                    .ok_or(AppError::Conflict)?,
            )
        }
    };
    let (comparison, direction) = match position {
        ProcessPosition::Latest => ("<=", "DESC"),
        ProcessPosition::Before { .. } => ("<", "DESC"),
        ProcessPosition::Anchor { .. } => (">=", "ASC"),
        ProcessPosition::After { .. } => (">", "ASC"),
    };
    let boundary = cursor_position.unwrap_or(i64::MAX as u64);
    let sql = format!(
        "SELECT id,position,length(CAST(payload AS BLOB))+160 AS bytes FROM message_parts
         WHERE message_id=?1 AND kind NOT IN ('context_baseline','response_end','continuation_reset') AND position {comparison} ?2
         ORDER BY position {direction} LIMIT ?3"
    );
    let mut candidates = query(
        c,
        &sql,
        params![
            message.to_string(),
            integer(boundary)?,
            crate::PROCESS_LIMIT as u32 + 1
        ],
        |row| {
            Ok(PartMetadata {
                id: id(row, "id")?,
                position: natural(row, "position")?,
                bytes: natural(row, "bytes")? as usize,
            })
        },
    )?;
    candidates.extend(temporary.iter().copied().filter(|part| match position {
        ProcessPosition::Latest => part.position <= boundary,
        ProcessPosition::Anchor { .. } => part.position >= boundary,
        ProcessPosition::Before { .. } => part.position < boundary,
        ProcessPosition::After { .. } => part.position > boundary,
    }));
    candidates.sort_unstable_by_key(|part| part.position);
    let forward = matches!(
        position,
        ProcessPosition::After { .. } | ProcessPosition::Anchor { .. }
    );
    if !forward {
        candidates.reverse();
    }
    let mut bytes = 0usize;
    let count = candidates
        .iter()
        .take(crate::PROCESS_LIMIT)
        .take_while(|part| {
            if bytes == 0 || bytes.saturating_add(part.bytes) <= crate::PROCESS_BYTES {
                bytes = bytes.saturating_add(part.bytes);
                true
            } else {
                false
            }
        })
        .count();
    if candidates
        .first()
        .is_some_and(|part| part.bytes > crate::MESSAGE_BYTES)
    {
        return Err(AppError::MessageTooLarge {
            message_id: message,
        }
        .into());
    }
    candidates.truncate(count);
    if !forward {
        candidates.reverse();
    }

    let (first, last) = c.query_row(
        "SELECT
          (SELECT position FROM message_parts WHERE message_id=?1 AND kind NOT IN ('context_baseline','response_end','continuation_reset') ORDER BY position LIMIT 1),
          (SELECT position FROM message_parts WHERE message_id=?1 AND kind NOT IN ('context_baseline','response_end','continuation_reset') ORDER BY position DESC LIMIT 1)",
        [message.to_string()],
        |row| Ok((row.get::<_, Option<i64>>(0)?.map(|value| value as u64), row.get::<_, Option<i64>>(1)?.map(|value| value as u64))),
    ).map_err(db)?;
    let first = first
        .into_iter()
        .chain(temporary.first().map(|part| part.position))
        .min();
    let last = last
        .into_iter()
        .chain(temporary.last().map(|part| part.position))
        .max();
    let cursor = |part: &PartMetadata| ProcessCursor {
        session_id: session,
        message_id: message,
        part_id: part.id,
        confirmed_through: confirmed.map(|(id, _)| id),
    };
    let range = ProcessRange {
        range_id: uuid::Uuid::new_v4().to_string(),
        session_id: session,
        message_id: message,
        start: candidates.first().map_or_else(
            || confirmed.map_or(0, |(_, position)| position + 1),
            |part| part.position,
        ),
        end: candidates.last().map_or_else(
            || confirmed.map_or(0, |(_, position)| position + 1),
            |part| part.position + 1,
        ),
        before: candidates
            .first()
            .filter(|part| first.is_some_and(|first| first < part.position))
            .map(cursor),
        after: candidates
            .last()
            .filter(|part| last.is_some_and(|last| last > part.position))
            .map(cursor),
    };
    let ids = encode(&candidates.iter().map(|part| part.id).collect::<Vec<_>>())?;
    let parts = query(
        c,
        "SELECT id,position,kind,payload FROM message_parts WHERE message_id=?1
         AND id IN (SELECT value FROM json_each(?2)) ORDER BY position",
        params![message.to_string(), ids],
        |row| {
            Ok(PartView {
                id: id(row, "id")?,
                position: natural(row, "position")?,
                durability: PartDurability::Confirmed,
                body: public_content_row(row)?,
            })
        },
    )?;
    Ok(ProcessPage { range, parts })
}

fn part_position(
    c: &Connection,
    message: MessageId,
    part: PartId,
    public: bool,
) -> Result<Option<u64>> {
    c.query_row(
        "SELECT position FROM message_parts WHERE message_id=?1 AND id=?2 AND (?3=0 OR kind NOT IN ('context_baseline','response_end','continuation_reset'))",
        params![message.to_string(), part.to_string(), public],
        |row| natural(row, "position"),
    ).optional().map_err(db)
}
