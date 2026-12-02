//! Bounded public reads over target Turn/Item tables. Never selects provider or image blobs.
use super::{branch_order, db, decode, id, natural, turns::turn_row, Result};
use crate::{
    ItemDetail, ItemDetailBody, ItemDurability, ItemOverview, ItemPhase, ItemPreview,
    MessageContentView, StatsAccumulator, StatsCoverage, TurnStats, MESSAGE_TEXT_BYTES,
    PREVIEW_CHARS,
};
use ash_core::{
    AppError, ItemBody, ItemId, MessageContent, ProjectId, SessionId, ToolProgress, ToolResource,
    Turn, TurnCursor, TurnHead, TurnId, TurnState,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;

// Match Rust's Unicode whitespace set. Unlike length(TEXT), comparison with the
// empty string treats an embedded NUL as a non-whitespace character.
macro_rules! nonblank_text {
    ($text:literal) => {
        concat!(
            "trim(",
            $text,
            ",char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288))<>''"
        )
    };
}
pub(super) use nonblank_text;

fn utf8_prefix(bytes: &[u8], budget: usize) -> Result<&str> {
    let bytes = &bytes[..bytes.len().min(budget)];
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).map_err(db)
        }
        Err(error) => Err(db(error)),
    }
}

pub(crate) fn has_output(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    last: Option<u64>,
) -> Result<bool> {
    c.query_row(
        concat!(
            "SELECT EXISTS(SELECT 1 FROM items i
             WHERE i.session_id=?1 AND i.turn_id=?2 AND (?3 IS NULL OR i.position<=?3)
               AND (i.kind='tool' OR (i.kind='message'
                 AND json_extract(i.body,'$.source.kind')='assistant'
                 AND EXISTS(SELECT 1 FROM json_each(i.body,'$.content') x
                   WHERE json_extract(x.value,'$.kind')='image'
                      OR (json_extract(x.value,'$.kind')='text' AND ",
            nonblank_text!("json_extract(x.value,'$.text')"),
            ")))))"
        ),
        params![
            session.to_string(),
            turn.to_string(),
            last.map(i64::try_from).transpose().map_err(db)?
        ],
        |row| row.get(0),
    )
    .map_err(db)
}

// Look for the last Text first. A blank Text masks earlier output rather than falling back to it.
fn copy_item(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    last: Option<u64>,
) -> Result<Option<ItemId>> {
    let last = last
        .map(i64::try_from)
        .transpose()
        .map_err(db)?
        .unwrap_or(i64::MAX);
    c.prepare_cached("WITH candidate AS (
         SELECT i.id, i.body FROM items i
         WHERE i.session_id=?1 AND i.turn_id=?2 AND i.position<=?3 AND i.kind='message'
           AND json_extract(i.body,'$.source.kind')='assistant'
           AND EXISTS(SELECT 1 FROM json_each(i.body,'$.content') x WHERE json_extract(x.value,'$.kind')='text')
         ORDER BY i.position DESC LIMIT 1
         ) SELECT id FROM candidate
         WHERE trim((SELECT json_extract(x.value,'$.text') FROM json_each(candidate.body,'$.content') x
             WHERE json_extract(x.value,'$.kind')='text' ORDER BY x.key DESC LIMIT 1), ?4) <> ''")
        .map_err(db)?
        .query_row(params![session.to_string(), turn.to_string(), last, crate::COPY_WHITESPACE], |r| id(r, "id"))
        .optional().map_err(db)
}

/// The caller supplies only the selected page's turn IDs and its visible position limits.
pub(crate) fn stats(
    c: &Connection,
    workspace: ProjectId,
    workspace_root: &std::path::Path,
    turns: &[(TurnId, Option<u64>)],
) -> Result<HashMap<TurnId, TurnStats>> {
    let mut accumulators: HashMap<_, _> = turns
        .iter()
        .map(|(id, _)| (*id, StatsAccumulator::new(workspace, workspace_root)))
        .collect();
    if turns.is_empty() {
        return Ok(HashMap::new());
    }
    let values = std::iter::repeat_n("(?,?)", turns.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("WITH selected(id,last) AS (VALUES {values}) SELECT i.turn_id, json_extract(i.body,'$.name') AS name, CASE WHEN length(CAST(coalesce(json_extract(i.body,'$.preview.resource.path'),json_extract(i.body,'$.preview.resource.url'),'') AS BLOB))<=4096 THEN json_extract(i.body,'$.preview.resource') END AS resource, json_extract(i.body,'$.progress.kind')='finished' AND json_type(i.body,'$.progress.result.Ok') IS NOT NULL AS success FROM selected s JOIN items i ON i.turn_id=s.id WHERE i.kind='tool' AND (s.last IS NULL OR i.position<=s.last)");
    let mut args = Vec::<rusqlite::types::Value>::with_capacity(turns.len() * 2);
    for (id, last) in turns {
        args.push(id.to_string().into());
        args.push(
            last.map(|v| i64::try_from(v).map_err(db))
                .transpose()?
                .into(),
        );
    }
    let mut statement = c.prepare(&sql).map_err(db)?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(args), |row| {
            let turn: TurnId = id(row, "turn_id")?;
            let resource = row
                .get::<_, Option<String>>("resource")?
                .map(decode::<ToolResource>)
                .transpose()?;
            Ok((
                turn,
                row.get::<_, String>("name")?,
                resource,
                row.get::<_, bool>("success")?,
            ))
        })
        .map_err(db)?;
    for row in rows {
        let (turn, name, resource, success) = row.map_err(db)?;
        if let Some(acc) = accumulators.get_mut(&turn) {
            acc.tool(&name, resource.as_ref(), success);
        }
    }
    Ok(accumulators
        .into_iter()
        .map(|(id, acc)| {
            let coverage = if turns
                .iter()
                .any(|(turn_id, last)| *turn_id == id && last.is_some())
            {
                StatsCoverage::Loaded
            } else {
                StatsCoverage::Complete
            };
            (id, acc.snapshot(coverage))
        })
        .collect())
}

/// Individual detail never selects provider or item_images. Resource bytes have a separate endpoint.
pub(crate) fn detail(c: &Connection, session: SessionId, item: ItemId) -> Result<ItemDetail> {
    let (turn_id, position, body): (TurnId, u64, ItemBody) = c
        .query_row(
            "SELECT turn_id, position, body FROM items WHERE id=?1 AND session_id=?2",
            params![item.to_string(), session.to_string()],
            |row| {
                Ok((
                    id(row, "turn_id")?,
                    natural(row, "position")?,
                    decode(row.get("body")?)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let body = match body {
        ItemBody::Message {
            source,
            content,
            submission,
            reply_to,
        } => ItemDetailBody::Message {
            source,
            submission,
            reply_to,
            content: content
                .into_iter()
                .enumerate()
                .map(|(index, value)| match value {
                    MessageContent::Text { text } => MessageContentView::Text {
                        text,
                        truncated: false,
                    },
                    MessageContent::Image {
                        media_type, alt, ..
                    } => MessageContentView::Image {
                        content_index: index as u64,
                        media_type,
                        alt,
                    },
                })
                .collect(),
        },
        ItemBody::Reasoning {
            text,
            elapsed_seconds,
        } => ItemDetailBody::Reasoning {
            text,
            elapsed_seconds,
        },
        ItemBody::Tool {
            call_id,
            name,
            progress,
            ..
        } => {
            let (input, result) = match progress {
                ToolProgress::Preparing { .. } => (None, None),
                ToolProgress::Running { input } => (Some(input), None),
                ToolProgress::Finished { input, result } => {
                    (Some(input), Some(serde_json::to_value(result).map_err(db)?))
                }
            };
            ItemDetailBody::Tool {
                call_id,
                name,
                input,
                result,
            }
        }
        ItemBody::Context { update } => ItemDetailBody::Context {
            update: update.update,
        },
        ItemBody::Summary { progress } => ItemDetailBody::Summary { progress },
        ItemBody::ContextBaseline { .. }
        | ItemBody::ResponseEnd { .. }
        | ItemBody::ContinuationReset => return Err(AppError::NotFound.into()),
    };
    Ok(ItemDetail {
        id: item,
        turn_id,
        position,
        durability: ItemDurability::Confirmed,
        body,
    })
}

/// Read a bounded page of item previews. Message bodies consume the caller's shared page budget.
pub(crate) fn overviews(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    start: u64,
    end: u64,
    budget: &mut usize,
) -> Result<Vec<ItemOverview>> {
    let mut stmt = c.prepare("SELECT id, position, kind, json_extract(body,'$.source.kind') AS source, json_extract(body,'$.submission') AS submission, json_type(body,'$.reply_to') AS reply_to, substr(json_extract(body,'$.text'),1,?5) AS text, json_extract(body,'$.elapsed_seconds') AS elapsed, json_extract(body,'$.call_id') AS call_id, substr(json_extract(body,'$.name'),1,?5) AS name, substr(json_extract(body,'$.preview.description'),1,?6) AS description, CASE WHEN length(CAST(coalesce(json_extract(body,'$.preview.resource.path'),json_extract(body,'$.preview.resource.url'),'') AS BLOB))<=4096 THEN json_extract(body,'$.preview.resource') END AS resource, json_extract(body,'$.preview.waiting_for_agent') AS waiting, json_extract(body,'$.progress.kind') AS phase, json_type(body,'$.progress.result.Ok') IS NOT NULL AS success, substr(coalesce(json_extract(body,'$.progress.text'),json_extract(body,'$.progress.error')),1,?5) AS summary, substr(json_extract(body,'$.update.text'),1,?5) AS context FROM items WHERE session_id=?1 AND turn_id=?2 AND position>=?3 AND position<?4 AND kind IN ('message','reasoning','tool','context','summary') ORDER BY position").map_err(db)?;
    let rows = stmt
        .query_map(
            params![
                session.to_string(),
                turn.to_string(),
                i64::try_from(start).map_err(db)?,
                i64::try_from(end).map_err(db)?,
                PREVIEW_CHARS as i64,
                crate::preview::PREVIEW_CHARS as i64
            ],
            |r| {
                Ok((
                    id(r, "id")?,
                    natural(r, "position")?,
                    r.get::<_, String>("kind")?,
                    r.get::<_, Option<String>>("source")?,
                    r.get::<_, Option<String>>("submission")?,
                    r.get::<_, Option<String>>("reply_to")?,
                    r.get::<_, Option<String>>("text")?,
                    r.get::<_, Option<i64>>("elapsed")?,
                    r.get::<_, Option<String>>("call_id")?,
                    r.get::<_, Option<String>>("name")?,
                    r.get::<_, Option<String>>("description")?,
                    r.get::<_, Option<String>>("resource")?,
                    r.get::<_, Option<bool>>("waiting")?,
                    r.get::<_, Option<String>>("phase")?,
                    r.get::<_, bool>("success")?,
                    r.get::<_, Option<String>>("summary")?,
                    r.get::<_, Option<String>>("context")?,
                ))
            },
        )
        .map_err(db)?;
    let mut result = Vec::new();
    for row in rows {
        let (
            id,
            position,
            kind,
            source,
            submission,
            reply_to,
            text,
            elapsed,
            call_id,
            name,
            description,
            resource,
            waiting,
            phase,
            success,
            summary,
            context,
        ) = row.map_err(db)?;
        let phase = match phase.as_deref() {
            Some("preparing") => ItemPhase::Preparing,
            Some("running") => ItemPhase::Running,
            Some("failed") => ItemPhase::Failed,
            Some("cancelled") => ItemPhase::Cancelled,
            Some("finished") if kind == "tool" && !success => ItemPhase::Failed,
            _ => ItemPhase::Finished,
        };
        let body = match kind.as_str() {
            "message" => {
                let source = source_preview(
                    c,
                    id,
                    source
                        .as_deref()
                        .ok_or_else(|| db("missing message source"))?,
                )?;
                let submission = submission
                    .filter(|v| v != "null")
                    .map(decode)
                    .transpose()
                    .map_err(db)?;
                let reply_to = if reply_to.as_deref().is_some_and(|v| v != "null") {
                    Some(reference_preview(c, id, "$.reply_to")?)
                } else {
                    None
                };
                let (content, mut has_detail) = message_content(c, id, budget)?;
                has_detail |= source.truncated()
                    || reply_to
                        .as_ref()
                        .is_some_and(crate::ReferencePreview::truncated);
                ItemPreview::Message {
                    source,
                    content,
                    submission,
                    reply_to,
                    has_detail,
                }
            }
            "reasoning" => ItemPreview::Reasoning {
                text: text.unwrap_or_default(),
                elapsed_seconds: u64::try_from(elapsed.unwrap_or_default()).map_err(db)?,
                finished: true,
            },
            "tool" => ItemPreview::Tool {
                call_id: ash_core::ToolCallId::from_provider(
                    call_id.ok_or_else(|| db("missing tool call id"))?,
                ),
                name: name.unwrap_or_default(),
                phase,
                description: description.unwrap_or_default(),
                resource: resource
                    .filter(|v| v != "null")
                    .map(decode)
                    .transpose()
                    .map_err(db)?,
                waiting_for_agent: phase == ItemPhase::Running && waiting.unwrap_or(false),
            },
            "context" => ItemPreview::Context {
                text: context.unwrap_or_default(),
            },
            "summary" => ItemPreview::Summary {
                phase,
                text: summary.unwrap_or_default(),
            },
            _ => return Err(db("unexpected item kind")),
        };
        result.push(ItemOverview {
            id,
            turn_id: turn,
            position,
            durability: ItemDurability::Confirmed,
            body,
        });
    }
    Ok(result)
}
/// Project a source selection inside SQLite before returning JSON to Rust.
fn reference_preview(c: &Connection, item: ItemId, path: &str) -> Result<crate::ReferencePreview> {
    let json: String = c.query_row(
        "SELECT CASE WHEN json_extract(body,?2||'.kind')='selection' THEN json_set(json_extract(body,?2),'$.items',json(coalesce((SELECT json_group_array(value) FROM (SELECT value FROM json_each(body,?2||'.items') LIMIT ?3)),'[]')),'$.truncated',json(CASE WHEN json_array_length(body,?2||'.items')>?3 THEN 'true' ELSE 'false' END)) ELSE json_extract(body,?2) END FROM items WHERE id=?1",
        params![item.to_string(), path, crate::REFERENCE_ITEMS_LIMIT as i64], |row| row.get(0),
    ).map_err(db)?;
    decode(json).map_err(db)
}
fn source_preview(c: &Connection, item: ItemId, kind: &str) -> Result<crate::MessageSourcePreview> {
    use crate::MessageSourcePreview as Source;
    Ok(match kind {
        "assistant" => Source::Assistant,
        "user" => Source::User,
        "goal" => Source::Goal { revision: c.query_row("SELECT json_extract(body,'$.source.revision') AS revision FROM items WHERE id=?1",[item.to_string()],|r| natural(r,"revision")).map_err(db)? },
        "channel" => {
            let (channel_id, sender) = c.query_row("SELECT substr(json_extract(body,'$.source.channel_id'),1,?2),substr(json_extract(body,'$.source.sender'),1,?2) FROM items WHERE id=?1",params![item.to_string(),PREVIEW_CHARS as i64],|r|Ok((r.get(0)?,r.get(1)?))).map_err(db)?;
            Source::Channel { channel_id, sender }
        }
        "agent" => Source::Agent { source: reference_preview(c,item,"$.source.source")? },
        "request_cancelled" => Source::RequestCancelled { request: reference_preview(c,item,"$.source.request")? },
        "agent_finished" => {
            let (execution, result_kind, detail, length, other, other_length): (ash_core::TurnRef, String, Option<String>, Option<i64>, Option<String>, Option<i64>) = c.query_row("SELECT json_extract(body,'$.source.execution'), json_extract(body,'$.source.result.kind'), substr(json_extract(body,'$.source.result.detail'),1,?2), length(json_extract(body,'$.source.result.detail')), substr(json_extract(body,'$.source.result.detail.Other'),1,?2), length(json_extract(body,'$.source.result.detail.Other')) FROM items WHERE id=?1",params![item.to_string(),PREVIEW_CHARS as i64],|r|Ok((decode(r.get(0)?)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(db)?;
            use crate::{StopReasonPreview as Stop, TurnResultPreview as ResultPreview};
            let result = match result_kind.as_str() {
                "yielded" => ResultPreview::Yielded,
                "cancelled" => ResultPreview::Cancelled,
                "interrupted" => ResultPreview::Interrupted,
                "truncated" => ResultPreview::Truncated,
                "failed" => ResultPreview::Failed { text: detail.ok_or_else(|| db("missing failed result"))?, truncated: length.unwrap_or_default() > PREVIEW_CHARS as i64 },
                "stopped" => ResultPreview::Stopped { reason: match (detail.as_deref(), other) {
                    (_, Some(text)) => Stop::Other { text, truncated: other_length.unwrap_or_default() > PREVIEW_CHARS as i64 },
                    (Some("EndTurn"), None) => Stop::EndTurn,
                    (Some("MaxTokens"), None) => Stop::MaxTokens,
                    _ => return Err(db("unknown stop reason")),
                } },
                _ => return Err(db("unknown turn result")),
            };
            Source::AgentFinished { execution, result }
        }
        _ => return Err(db("unknown message source")),
    })
}

fn message_content(
    c: &Connection,
    item: ItemId,
    budget: &mut usize,
) -> Result<(Vec<MessageContentView>, bool)> {
    // TEXT substr stops at NUL. A bounded byte slice preserves it; Rust handles a
    // multibyte character split by either the SQL slice or the shared page budget.
    let mut statement = c.prepare("SELECT CAST(j.key AS INTEGER) AS idx, json_extract(j.value,'$.kind') AS kind, substr(CAST(json_extract(j.value,'$.text') AS BLOB),1,?2) AS text, length(CAST(json_extract(j.value,'$.text') AS BLOB)) AS bytes, substr(json_extract(j.value,'$.media_type'),1,512) AS media_type, substr(json_extract(j.value,'$.alt'),1,512) AS alt FROM items i, json_each(i.body,'$.content') j WHERE i.id=?1 ORDER BY idx LIMIT 65").map_err(db)?;
    let mut rows = statement
        .query(params![
            item.to_string(),
            (*budget).min(MESSAGE_TEXT_BYTES) as i64
        ])
        .map_err(db)?;
    let mut content = Vec::new();
    let mut has_detail = false;
    while let Some(row) = rows.next().map_err(db)? {
        if content.len() == crate::MESSAGE_CONTENT_LIMIT {
            has_detail = true;
            break;
        }
        let kind: String = row.get("kind").map_err(db)?;
        match kind.as_str() {
            "text" => {
                let prefix = row.get_ref("text").map_err(db)?;
                let text = utf8_prefix(
                    prefix.as_blob_or_null().map_err(db)?.unwrap_or_default(),
                    *budget,
                )?;
                *budget -= text.len();
                let bytes: Option<i64> = row.get("bytes").map_err(db)?;
                let truncated =
                    usize::try_from(bytes.unwrap_or_default()).map_err(db)? > text.len();
                has_detail |= truncated;
                content.push(MessageContentView::Text {
                    text: text.to_owned(),
                    truncated,
                });
            }
            "image" => {
                has_detail = true;
                content.push(MessageContentView::Image {
                    content_index: natural(row, "idx").map_err(db)?,
                    media_type: row
                        .get::<_, Option<String>>("media_type")
                        .map_err(db)?
                        .unwrap_or_default(),
                    alt: row.get("alt").map_err(db)?,
                });
            }
            _ => return Err(db("unknown message content kind")),
        }
    }
    Ok((content, has_detail))
}

/// Traverse only turn metadata; the selected page alone is aggregated and projected.
struct HistoryRows {
    turns: Vec<(Turn, Option<u64>)>,
    has_before: bool,
    has_after: bool,
}

fn exact_history_rows(
    c: &Connection,
    session: SessionId,
    head_cursor: Option<TurnCursor>,
    position: crate::HistoryPosition,
    limit: crate::HistoryLimit,
) -> Result<HistoryRows> {
    let mut ancestry = branch_order::ReadAncestry::new(head_cursor);
    let mut path = Vec::new();
    let mut has_older = false;
    while let Some((turn_id, cursor)) = ancestry.step()? {
        let turn = c.query_row("SELECT id,session_id,branch_id,created_at,state FROM turns WHERE id=?1 AND session_id=?2", params![turn_id.to_string(),session.to_string()], turn_row).optional().map_err(db)?.ok_or(AppError::Conflict)?;
        let last = branch_order::item_end_position(c, session, cursor)?;
        ancestry.follow(&turn.state)?;
        let reached_anchor = matches!(position, crate::HistoryPosition::Anchor { turn_id: anchor } if anchor == turn_id);
        if reached_anchor {
            has_older = matches!(
                turn.state,
                TurnState::Running {
                    parent: Some(_),
                    ..
                } | TurnState::Finished {
                    parent: Some(_),
                    ..
                }
            );
        }
        path.push((turn, last));
        if reached_anchor {
            break;
        }
    }
    path.reverse();
    let index = |id| {
        path.iter()
            .position(|(turn, _)| turn.id == id)
            .ok_or(AppError::NotFound)
    };
    let (start, end) = match position {
        crate::HistoryPosition::Latest => (path.len().saturating_sub(limit.get()), path.len()),
        crate::HistoryPosition::Before { turn_id } => {
            let end = index(turn_id)?;
            (end.saturating_sub(limit.get()), end)
        }
        crate::HistoryPosition::Anchor { turn_id } => {
            let start = index(turn_id)?;
            (start, (start + limit.get()).min(path.len()))
        }
        crate::HistoryPosition::After { turn_id } => {
            let start = index(turn_id)? + 1;
            (start, (start + limit.get()).min(path.len()))
        }
    };
    Ok(HistoryRows {
        has_before: has_older || start > 0,
        has_after: end < path.len(),
        turns: path.drain(start..end).collect(),
    })
}

fn bounded_history_rows(
    c: &Connection,
    session: SessionId,
    head_cursor: Option<TurnCursor>,
    before: Option<TurnId>,
    limit: crate::HistoryLimit,
) -> Result<Option<HistoryRows>> {
    let Some(segments) = branch_order::ordered_segments(c, session, head_cursor)? else {
        return Ok(None);
    };
    let (start, boundary) = if let Some(turn_id) = before {
        let (owner, sequence): (ash_core::BranchId, i64) = c.query_row(
            "SELECT branch_id,rowid FROM turns WHERE id=?1 AND session_id=?2 AND state_kind IN ('running','finished')",
            params![turn_id.to_string(), session.to_string()], |r| Ok((id(r, "branch_id")?, r.get("rowid")?)),
        ).optional().map_err(db)?.ok_or(AppError::NotFound)?;
        let start = segments
            .iter()
            .position(|segment| segment.owner == owner && sequence <= segment.upper)
            .ok_or(AppError::NotFound)?;
        (start, Some(sequence))
    } else {
        (0, None)
    };
    // Rowids order turns only within each segment. Older fork segments are not
    // constrained by the cursor's rowid on a different branch.
    let mut turns = Vec::new();
    let wanted = limit.get() + 1;
    for (index, segment) in segments[start..].iter().enumerate() {
        let edge = if index == 0 { boundary } else { None };
        turns.extend(
            segment
                .turns_before(c, session, edge, wanted - turns.len())?
                .into_iter()
                .map(|(turn, _)| {
                    let last = segment.last_for(turn.id);
                    (turn, last)
                }),
        );
        if turns.len() == wanted {
            break;
        }
    }
    let has_before = turns.len() == wanted;
    turns.truncate(limit.get());
    turns.reverse();
    Ok(Some(HistoryRows {
        turns,
        has_before,
        has_after: before.is_some(),
    }))
}

pub(crate) fn history(
    c: &Connection,
    branch_id: ash_core::BranchId,
    position: crate::HistoryPosition,
    limit: crate::HistoryLimit,
) -> Result<crate::TurnHistoryPage> {
    use std::sync::Arc;
    let (session, head, ordered): (SessionId, Option<TurnHead>, bool) = c
        .query_row(
            "SELECT session_id,head,rowid_ordered FROM branches WHERE id=?1",
            [branch_id.to_string()],
            |r| {
                Ok((
                    id(r, "session_id")?,
                    r.get::<_, Option<String>>("head")?
                        .map(decode)
                        .transpose()?,
                    r.get("rowid_ordered")?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let head_cursor = branch_order::endpoint(head.as_ref());
    let visible_cursor = match head.as_ref() {
        Some(TurnHead::Running { turn_id }) => c
            .query_row(
                "SELECT id FROM items WHERE turn_id=?1 ORDER BY position DESC LIMIT 1",
                [turn_id.to_string()],
                |r| id(r, "id"),
            )
            .optional()
            .map_err(db)?
            .map(|item_id| TurnCursor::ThroughItem {
                turn_id: *turn_id,
                item_id,
            }),
        _ => head_cursor,
    };
    let selected = match position {
        crate::HistoryPosition::Latest if ordered => {
            bounded_history_rows(c, session, head_cursor, None, limit)?
        }
        crate::HistoryPosition::Before { turn_id } if ordered => {
            bounded_history_rows(c, session, head_cursor, Some(turn_id), limit)?
        }
        _ => None,
    };
    let selected = match selected {
        Some(selected) => selected,
        None => exact_history_rows(c, session, head_cursor, position, limit)?,
    };
    let page = &selected.turns;
    let mut turn_stats = if page.is_empty() {
        HashMap::new()
    } else {
        let (workspace, root) = super::workspaces::stats_workspace(c, session)?;
        let selected = page
            .iter()
            .map(|(turn, last)| (turn.id, *last))
            .collect::<Vec<_>>();
        stats(c, workspace, &root, &selected)?
    };
    let turns = page
        .iter()
        .map(|(turn, last)| {
            let mut view = crate::TurnView::new(turn, has_output(c, session, turn.id, *last)?);
            view.stats = turn_stats.remove(&turn.id);
            Ok(Arc::new(view))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut targets = Vec::new();
    let mut copy_items = std::collections::BTreeMap::new();
    let mut messages_complete = true;
    for (turn, last) in page {
        if matches!(turn.state, TurnState::Finished { .. }) {
            if let Some(item) = copy_item(c, session, turn.id, *last)? {
                copy_items.insert(turn.id, item);
            }
        }
        let mut stmt = c.prepare("SELECT position FROM items WHERE session_id=?1 AND turn_id=?2 AND kind='message' AND (?3 IS NULL OR position<=?3) AND ((position=0 AND json_type(body,'$.submission')='object') OR (position=(SELECT max(j.position) FROM items j WHERE j.session_id=?1 AND j.turn_id=?2 AND j.kind IN ('message','reasoning','tool','context','summary') AND (?3 IS NULL OR j.position<=?3)) AND json_extract(body,'$.source.kind')='assistant' AND EXISTS(SELECT 1 FROM json_each(body,'$.content') x WHERE json_extract(x.value,'$.kind') IN ('text','image')))) ORDER BY position").map_err(db)?;
        let last = last.map(|v| i64::try_from(v).map_err(db)).transpose()?;
        let positions = stmt
            .query_map(
                params![session.to_string(), turn.id.to_string(), last],
                |r| natural(r, "position"),
            )
            .map_err(db)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db)?;
        let count: i64 = c.query_row("SELECT count(*) FROM items WHERE session_id=?1 AND turn_id=?2 AND kind='message' AND (?3 IS NULL OR position<=?3)", params![session.to_string(), turn.id.to_string(), last], |r| r.get(0)).map_err(db)?;
        if count != positions.len() as i64 {
            messages_complete = false;
        }
        targets.extend(positions.into_iter().map(|position| (turn.id, position)));
    }
    let max_messages = crate::PAGE_BYTES / 1024;
    if targets.len() > max_messages {
        messages_complete = false;
        targets.drain(..targets.len() - max_messages);
    }
    let mut items = Vec::new();
    let mut budget = crate::PAGE_BYTES;
    let count = targets.len();
    for (index, (turn_id, position)) in targets.into_iter().enumerate() {
        let allocation = (budget / (count - index)).min(crate::MESSAGE_TEXT_BYTES);
        let mut remaining = allocation;
        items.extend(overviews(
            c,
            session,
            turn_id,
            position,
            position.saturating_add(1),
            &mut remaining,
        )?);
        budget -= allocation - remaining;
    }
    let visible_ends = page
        .iter()
        .map(|(turn, last)| match last {
            Some(position) => c
                .query_row(
                    "SELECT id FROM items WHERE turn_id=?1 AND position=?2",
                    params![turn.id.to_string(), i64::try_from(*position).map_err(db)?],
                    |r| id(r, "id"),
                )
                .map(|item_id| {
                    Some(TurnCursor::ThroughItem {
                        turn_id: turn.id,
                        item_id,
                    })
                })
                .map_err(db),
            None if matches!(head, Some(TurnHead::Running { turn_id }) if turn_id == turn.id) => {
                Ok(visible_cursor)
            }
            None => Ok(Some(TurnCursor::EndOfTurn { turn_id: turn.id })),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::TurnHistoryPage {
        range: crate::HistoryWindow {
            branch_id,
            visible_cursor,
            visible_ends,
            copy_items,
            messages_complete,
            turn_ids: page.iter().map(|(turn, _)| turn.id).collect(),
            before: if selected.has_before {
                page.first().map(|(turn, _)| turn.id)
            } else {
                None
            },
            after: if selected.has_after {
                page.last().map(|(turn, _)| turn.id)
            } else {
                None
            },
        },
        turns,
        items,
    })
}

pub(crate) enum SelectedItem {
    Stored(Box<ItemOverview>),
    Temporary(crate::ItemCursor),
}
pub(crate) struct SelectedPage {
    pub range: crate::ItemRange,
    pub items: Vec<SelectedItem>,
}

pub(crate) fn materialize_items(
    slots: Vec<SelectedItem>,
    mut temporary: impl FnMut(crate::ItemCursor) -> Option<ItemOverview>,
) -> Result<Vec<ItemOverview>> {
    let mut budget = crate::PAGE_BYTES;
    let count = slots.len();
    slots
        .into_iter()
        .enumerate()
        .map(|(index, slot)| {
            let mut item = match slot {
                SelectedItem::Stored(item) => *item,
                SelectedItem::Temporary(cursor) => temporary(cursor)
                    .filter(|item| item.position == cursor.position)
                    .ok_or(AppError::Conflict)?,
            };
            let allotted = (budget / (count - index)).min(MESSAGE_TEXT_BYTES);
            let mut allocation = allotted;
            if let ItemPreview::Message {
                content,
                has_detail,
                ..
            } = &mut item.body
            {
                for entry in content {
                    if let MessageContentView::Text { text, truncated } = entry {
                        if text.len() > allocation {
                            let mut end = allocation;
                            while !text.is_char_boundary(end) {
                                end -= 1;
                            }
                            text.truncate(end);
                            *truncated = true;
                            *has_detail = true;
                        }
                        allocation -= text.len();
                    }
                }
            }
            budget -= allotted - allocation;
            Ok(item)
        })
        .collect()
}

/// The caller must prove the selected branch's visible endpoint and pass its last position.
pub(super) fn select_items(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: crate::ItemPosition,
    visible_last: Option<u64>,
    temporary: &[crate::ItemCursor],
    bounds: Option<(u64, u64)>,
) -> Result<SelectedPage> {
    let exists: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE id=?1 AND session_id=?2)",
            params![turn.to_string(), session.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !exists {
        return Err(AppError::NotFound.into());
    }
    let last = visible_last
        .map(|value| i64::try_from(value).map_err(db))
        .transpose()?;
    let mut seen_ids = std::collections::HashSet::new();
    let mut seen_positions = std::collections::HashSet::new();
    for item in temporary {
        if item.turn_id != turn
            || !seen_ids.insert(item.item_id)
            || !seen_positions.insert(item.position)
        {
            return Err(AppError::Conflict.into());
        }
        // These are independent conflicts. A single OR under turn_id can make
        // SQLite scan the turn instead of seeking by id and by (turn_id, position).
        let conflicting: bool = c
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM items WHERE id=?2 AND turn_id=?1 AND position<>?3)
                 OR EXISTS(SELECT 1 FROM items WHERE turn_id=?1 AND position=?3 AND id<>?2)",
                params![
                    turn.to_string(),
                    item.item_id.to_string(),
                    i64::try_from(item.position).map_err(db)?
                ],
                |r| r.get(0),
            )
            .map_err(db)?;
        if conflicting {
            return Err(AppError::Conflict.into());
        }
    }
    let identities = temporary
        .iter()
        .filter(|item| {
            bounds.is_none_or(|(start, end)| item.position >= start && item.position < end)
        })
        .map(|item| serde_json::json!({"id":item.item_id,"position":item.position}))
        .collect::<Vec<_>>();
    let identities = serde_json::to_string(&identities).map_err(db)?;
    let item_kinds = "kind IN ('message','reasoning','tool','context','summary')";
    let visible = if bounds.is_some() {
        // A visible live member can overlap its newly stored representation.
        // Prefer the stored item, even if that representation has become hidden.
        format!("(({})>0 OR ({item_kinds} AND id IN (SELECT json_extract(value,'$.id') FROM json_each(?6))))", super::timeline::SHAPE)
    } else {
        item_kinds.to_owned()
    };
    let cte = format!("WITH candidate AS (SELECT id,position,1 AS stored FROM items WHERE session_id=?1 AND turn_id=?2 AND (?3 IS NULL OR position<=?3) AND {visible} {} UNION ALL SELECT json_extract(j.value,'$.id'),json_extract(j.value,'$.position'),0 FROM json_each(?6) j WHERE (?3 IS NULL OR json_extract(j.value,'$.position')<=?3) AND NOT EXISTS (SELECT 1 FROM items i WHERE i.id=json_extract(j.value,'$.id')))", bounds.map_or_else(String::new, |(start,end)| format!(" AND position>={start} AND position<{end}")));
    let cursor = match position {
        crate::ItemPosition::Latest => None,
        crate::ItemPosition::Before { cursor }
        | crate::ItemPosition::Anchor { cursor }
        | crate::ItemPosition::After { cursor } => Some(cursor),
    };
    if let Some(cursor) = cursor {
        if cursor.turn_id != turn {
            return Err(AppError::NotFound.into());
        }
        let sql =
            format!("{cte} SELECT EXISTS(SELECT 1 FROM candidate WHERE id=?4 AND position=?5)");
        let valid: bool = c
            .query_row(
                &sql,
                params![
                    session.to_string(),
                    turn.to_string(),
                    last,
                    cursor.item_id.to_string(),
                    i64::try_from(cursor.position).map_err(db)?,
                    identities
                ],
                |r| r.get(0),
            )
            .map_err(db)?;
        if !valid {
            return Err(AppError::NotFound.into());
        }
    }
    let (predicate, desc) = match position {
        crate::ItemPosition::Latest => ("1", true),
        crate::ItemPosition::Before { .. } => ("position<?4", true),
        crate::ItemPosition::Anchor { .. } => ("position>=?4", false),
        crate::ItemPosition::After { .. } => ("position>?4", false),
    };
    let sql = format!(
        "{cte} SELECT id,position,stored FROM candidate WHERE {predicate} ORDER BY position {} LIMIT ?5",
        if desc { "DESC" } else { "ASC" }
    );
    let offset = cursor
        .map(|cursor| i64::try_from(cursor.position).map_err(db))
        .transpose()?;
    let mut stmt = c.prepare(&sql).map_err(db)?;
    let mut keys = stmt
        .query_map(
            params![
                session.to_string(),
                turn.to_string(),
                last,
                offset,
                crate::ITEM_LIMIT as i64,
                identities
            ],
            |r| {
                Ok((
                    crate::ItemCursor {
                        turn_id: turn,
                        item_id: id(r, "id")?,
                        position: natural(r, "position")?,
                    },
                    r.get::<_, bool>("stored")?,
                ))
            },
        )
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;
    if desc {
        keys.reverse();
    }
    let bounds = |comparison: &str, position: u64| -> Result<bool> {
        let sql =
            format!("{cte} SELECT EXISTS(SELECT 1 FROM candidate WHERE position {comparison} ?4)");
        c.query_row(
            &sql,
            params![
                session.to_string(),
                turn.to_string(),
                last,
                i64::try_from(position).map_err(db)?,
                rusqlite::types::Null,
                identities
            ],
            |r| r.get(0),
        )
        .map_err(db)
    };
    let before = match keys.first() {
        Some((cursor, _)) if bounds("<", cursor.position)? => Some(*cursor),
        _ => None,
    };
    let after = match keys.last() {
        Some((cursor, _)) if bounds(">", cursor.position)? => Some(*cursor),
        _ => None,
    };
    project_item_page(c, session, turn, keys, before, after)
}

pub(super) fn project_item_page(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    keys: Vec<(crate::ItemCursor, bool)>,
    before: Option<crate::ItemCursor>,
    after: Option<crate::ItemCursor>,
) -> Result<SelectedPage> {
    let start = keys.first().map_or(0, |(cursor, _)| cursor.position);
    let end = keys
        .last()
        .map_or(start, |(cursor, _)| cursor.position.saturating_add(1));
    let mut result = Vec::new();
    let mut budget = crate::PAGE_BYTES;
    let count = keys.len();
    for (index, (cursor, stored)) in keys.into_iter().enumerate() {
        let mut allocation = (budget / (count - index)).min(crate::MESSAGE_TEXT_BYTES);
        let allotted = allocation;
        if stored {
            result.extend(
                overviews(
                    c,
                    session,
                    turn,
                    cursor.position,
                    cursor.position.saturating_add(1),
                    &mut allocation,
                )?
                .into_iter()
                .map(|item| SelectedItem::Stored(Box::new(item))),
            );
        } else {
            result.push(SelectedItem::Temporary(cursor));
        }
        budget -= allotted - allocation;
    }
    Ok(SelectedPage {
        range: crate::ItemRange {
            session_id: session,
            turn_id: turn,
            start,
            end,
            before,
            after,
        },
        items: result,
    })
}

/// Pending queue, ordered by the immutable submission order on canonical inputs.
pub(crate) fn queue(
    c: &Connection,
    session: SessionId,
    branch: ash_core::BranchId,
    after: Option<ash_core::QueueOrder>,
) -> Result<crate::QueuePage> {
    use ash_core::{QueueOrder, Turn};
    use std::sync::Arc;
    let exists: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM branches WHERE id=?1 AND session_id=?2)",
            params![branch.to_string(), session.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    if !exists {
        return Err(AppError::NotFound.into());
    }
    let after_value = after.map(|v| i64::try_from(v.0).map_err(db)).transpose()?;
    let mut stmt=c.prepare("SELECT t.id,t.session_id,t.branch_id,t.created_at,t.state,json_extract(i.body,'$.submission.queue_order') AS queue_order FROM turns t JOIN items i ON i.id=t.first_item_id AND i.turn_id=t.id WHERE t.session_id=?1 AND t.branch_id=?2 AND t.state_kind='pending' AND (?3 IS NULL OR json_extract(i.body,'$.submission.queue_order')>?3) ORDER BY json_extract(i.body,'$.submission.queue_order') LIMIT ?4").map_err(db)?;
    let mut rows = stmt
        .query_map(
            params![
                session.to_string(),
                branch.to_string(),
                after_value,
                (crate::HISTORY_LIMIT + 1) as i64
            ],
            |r| {
                Ok((
                    Turn {
                        id: id(r, "id")?,
                        session_id: id(r, "session_id")?,
                        branch_id: id(r, "branch_id")?,
                        created_at: r.get("created_at")?,
                        state: decode(r.get("state")?)?,
                    },
                    QueueOrder(natural(r, "queue_order")?),
                ))
            },
        )
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;
    let more = rows.len() > crate::HISTORY_LIMIT;
    rows.truncate(crate::HISTORY_LIMIT);
    let next = if more {
        rows.last().map(|(_, order)| *order)
    } else {
        None
    };
    let mut budget = crate::PAGE_BYTES;
    let mut turns = Vec::new();
    let mut items = Vec::new();
    let count = rows.len();
    for (index, (turn, _)) in rows.into_iter().enumerate() {
        let allocation = (budget / (count - index)).min(crate::MESSAGE_TEXT_BYTES);
        let mut remaining = allocation;
        items.extend(overviews(c, session, turn.id, 0, 1, &mut remaining)?);
        budget -= allocation - remaining;
        turns.push(Arc::new(crate::TurnView::new(&turn, false)));
    }
    Ok(crate::QueuePage {
        branch_id: branch,
        after,
        turns,
        items,
        next,
    })
}

/// Verify an item page belongs to the selected branch and return its frozen upper position.
/// `None` means the whole turn is visible; `NotFound` means the turn is not on the path.
pub(crate) fn visible_limit(
    c: &Connection,
    branch: ash_core::BranchId,
    target: TurnId,
) -> Result<Option<u64>> {
    let (session, head): (SessionId, Option<TurnHead>) = c
        .query_row(
            "SELECT session_id,head FROM branches WHERE id=?1",
            [branch.to_string()],
            |r| {
                Ok((
                    id(r, "session_id")?,
                    r.get::<_, Option<String>>("head")?
                        .map(decode)
                        .transpose()?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let mut ancestry = branch_order::ReadAncestry::new(branch_order::endpoint(head.as_ref()));
    while let Some((turn_id, cursor)) = ancestry.step()? {
        let state: TurnState = c
            .query_row(
                "SELECT state FROM turns WHERE id=?1 AND session_id=?2",
                params![turn_id.to_string(), session.to_string()],
                |r| decode(r.get(0)?),
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::Conflict)?;
        if turn_id == target {
            return branch_order::item_end_position(c, session, cursor);
        }
        ancestry.follow(&state)?;
    }
    Err(AppError::NotFound.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ItemBody, MessageContent, MessageSource, ToolCallId, ToolOutput, ToolPreview};
    fn fixture() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE turns(id TEXT,session_id TEXT); CREATE TABLE items(id TEXT,session_id TEXT,turn_id TEXT,position INTEGER,body TEXT,kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL); CREATE TABLE item_images(item_id TEXT,content_index INTEGER,data BLOB);").unwrap();
        c
    }
    fn insert(
        c: &Connection,
        session: SessionId,
        turn: TurnId,
        id: ItemId,
        position: u64,
        body: &ItemBody,
    ) {
        c.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
            params![
                id.to_string(),
                session.to_string(),
                turn.to_string(),
                position as i64,
                serde_json::to_string(body).unwrap()
            ],
        )
        .unwrap();
    }
    #[tokio::test]
    async fn persisted_assistant_previews_preserve_nul_and_report_output() {
        use crate::storage::{transactions::Confirmation, StartPermission, Store};
        use crate::{HistoryLimit, HistoryPosition, ItemPosition};
        use ash_core::{InputMode, TurnResult, Usage};

        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let session = crate::tests::store_root(&store, directory.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        let nul_text = "\0界";
        let before_emoji = "a".repeat(MESSAGE_TEXT_BYTES - nul_text.len() - 1);
        let complete = |text: &str| MessageContentView::Text {
            text: text.into(),
            truncated: false,
        };
        for (text, expected, has_output, has_detail) in [
            (
                vec![" \u{85}\u{3000}".into()],
                vec![complete(" \u{85}\u{3000}")],
                false,
                false,
            ),
            (vec![nul_text.into()], vec![complete(nul_text)], true, false),
            (
                vec![nul_text.into(), format!("{before_emoji}🙂tail")],
                vec![
                    complete(nul_text),
                    MessageContentView::Text {
                        text: before_emoji.clone(),
                        truncated: true,
                    },
                ],
                true,
                true,
            ),
        ] {
            store
                .send_mode(
                    branch,
                    ItemId::new(),
                    "question".into(),
                    None,
                    None,
                    InputMode::Followup,
                )
                .await
                .unwrap();
            let (input, turn) = store
                .claim_authorized(branch, StartPermission::Queued)
                .await
                .unwrap()
                .unwrap();
            let output = ItemId::new();
            store
                .confirm(
                    turn.id,
                    Confirmation {
                        expected_next_position: 1,
                        items: vec![ash_core::Item {
                            id: output,
                            session_id: session,
                            turn_id: turn.id,
                            position: 1,
                            body: ItemBody::Message {
                                source: MessageSource::Assistant,
                                content: text
                                    .into_iter()
                                    .map(|text| MessageContent::Text { text })
                                    .collect(),
                                submission: None,
                                reply_to: None,
                            },
                            provider: None,
                        }],
                        consume: vec![],
                        accept_initial: true,
                        usage: Usage::default(),
                    },
                    Default::default(),
                )
                .await
                .unwrap();
            store
                .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
                .await
                .unwrap();

            let expected = ItemPreview::Message {
                source: crate::MessageSourcePreview::Assistant,
                content: expected,
                submission: None,
                reply_to: None,
                has_detail,
            };
            let history = store
                .history_page(
                    session,
                    branch,
                    HistoryPosition::Latest,
                    HistoryLimit::new(1).unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(history.turns[0].has_output, has_output);
            let preview = history.items.iter().find(|item| item.id == output).unwrap();
            assert_eq!(preview.body, expected);

            let timeline = store
                .timeline_page(session, session, branch, turn.id, ItemPosition::Latest)
                .await
                .unwrap();
            if has_output {
                let [crate::TimelineRow::Item { item: initial }, crate::TimelineRow::Item { item: preview }] =
                    timeline.rows.as_slice()
                else {
                    panic!("expected initial input and confirmed assistant preview");
                };
                assert_eq!(initial.id, input.id);
                assert_eq!(preview.id, output);
                assert_eq!(preview.body, expected);
            } else {
                assert!(
                    matches!(timeline.rows.as_slice(), [crate::TimelineRow::Item { item: initial }] if initial.id == input.id)
                );
            }
        }
        store.close().await.unwrap();
    }

    #[test]
    fn collaboration_item_overviews_preserve_typed_sources_and_match_live_previews() {
        use ash_core::{
            BranchId, InputMode, QueueOrder, Reference, Submission, TurnRef, TurnResult,
        };

        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        let execution = TurnRef {
            session_id: SessionId::new(),
            turn_id: TurnId::new(),
        };
        let reference = Reference::Turn {
            target: execution.clone(),
        };
        let items = [
            (
                MessageSource::Agent {
                    source: reference.clone(),
                },
                InputMode::Steer,
            ),
            (
                MessageSource::AgentFinished {
                    execution,
                    result: TurnResult::Cancelled,
                },
                InputMode::Inject,
            ),
            (
                MessageSource::RequestCancelled { request: reference },
                InputMode::Followup,
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(position, (source, mode))| ash_core::Item {
            id: ItemId::new(),
            session_id: session,
            turn_id: turn,
            position: position as u64,
            body: ItemBody::Message {
                source,
                content: vec![MessageContent::Text {
                    text: "é".repeat(200),
                }],
                submission: Some(Submission {
                    original_branch_id: BranchId::new(),
                    original_mode: mode,
                    queue_order: QueueOrder(position as u64 + 1),
                    created_at: "submitted".into(),
                }),
                reply_to: None,
            },
            provider: None,
        });
        let mut live_budget = crate::PAGE_BYTES;
        let expected = items
            .map(|item| {
                insert(&c, session, turn, item.id, item.position, &item.body);
                ItemOverview::new(&item, ItemDurability::Confirmed, &mut live_budget).unwrap()
            })
            .collect::<Vec<_>>();
        let mut budget = crate::PAGE_BYTES;
        let persisted = overviews(&c, session, turn, 0, 3, &mut budget).unwrap();
        assert_eq!(persisted, expected);
    }

    #[test]
    fn selected_page_statistics_match_live_accumulator_and_partial_scope() {
        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        let workspace = ProjectId::new();
        let resource = ToolResource::Edit {
            path: "src/./lib.rs".into(),
        };
        let tool = ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: "edit".into(),
            preview: Box::new(ToolPreview {
                resource: Some(resource.clone()),
                ..Default::default()
            }),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"private":"hidden"}),
                result: Ok(ToolOutput::from("secret")),
            },
        };
        insert(&c, session, turn, ItemId::new(), 0, &tool);
        let absolute = ToolResource::Edit {
            path: "/workspace/src/lib.rs".into(),
        };
        let mut second = tool.clone();
        if let ItemBody::Tool { preview, .. } = &mut second {
            preview.resource = Some(absolute.clone());
        }
        insert(&c, session, turn, ItemId::new(), 1, &second);
        let root = std::path::Path::new("/workspace");
        let mut live = StatsAccumulator::new(workspace, root);
        live.tool("edit", Some(&resource), true);
        live.tool("edit", Some(&absolute), true);
        let expected = live.snapshot(StatsCoverage::Complete);
        assert_eq!(expected.edited_files, Some(1));
        assert_eq!(
            stats(&c, workspace, root, &[(turn, None)]).unwrap()[&turn],
            expected
        );
        assert_eq!(
            stats(&c, workspace, root, &[(turn, Some(0))]).unwrap()[&turn].coverage,
            StatsCoverage::Loaded
        );
    }
    #[test]
    fn overviews_bound_text_and_never_load_private_tool_data_or_images() {
        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        let message = ItemId::new();
        insert(
            &c,
            session,
            turn,
            message,
            0,
            &ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![
                    MessageContent::Text {
                        text: "é".repeat(20_000),
                    },
                    MessageContent::Image {
                        media_type: "image/png".into(),
                        data: Default::default(),
                        alt: None,
                    },
                ],
                submission: None,
                reply_to: None,
            },
        );
        c.execute(
            "INSERT INTO item_images VALUES(?1,1,?2)",
            params![message.to_string(), vec![255u8; 1000]],
        )
        .unwrap();
        let tool = ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: "custom".into(),
            preview: Box::new(ToolPreview {
                description: "中".repeat(200),
                ..Default::default()
            }),
            progress: ToolProgress::Running {
                input: serde_json::json!({"private":"secret"}),
            },
        };
        insert(&c, session, turn, ItemId::new(), 1, &tool);
        let mut budget = 64;
        let values = overviews(&c, session, turn, 0, 2, &mut budget).unwrap();
        let json = serde_json::to_string(&values).unwrap();
        assert!(!json.contains("private"));
        assert!(!json.contains("secret"));
        assert!(matches!(
            &values[1].body,
            crate::ItemPreview::Tool {
                phase: ItemPhase::Running,
                description,
                ..
            } if description == &"中".repeat(160)
        ));
        assert_eq!(budget, 0);
        assert!(
            matches!(&values[0].body,crate::ItemPreview::Message {content,has_detail:true,..} if matches!(&content[0],MessageContentView::Text {text,truncated:true} if text.len()==64))
        );
    }
    #[test]
    fn stored_tool_overviews_expose_waiting_only_while_running() {
        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        let items = [
            ToolProgress::Running {
                input: serde_json::json!({}),
            },
            ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Ok(ToolOutput::from("returned")),
            },
            ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Err("interrupted".into()),
            },
        ]
        .into_iter()
        .enumerate()
        .map(|(position, progress)| ash_core::Item {
            id: ItemId::new(),
            session_id: session,
            turn_id: turn,
            position: position as u64,
            body: ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "wait".into(),
                preview: Box::new(ToolPreview {
                    waiting_for_agent: true,
                    ..Default::default()
                }),
                progress,
            },
            provider: None,
        })
        .collect::<Vec<_>>();
        for item in &items {
            insert(&c, session, turn, item.id, item.position, &item.body);
        }
        let mut budget = crate::PAGE_BYTES;
        let expected = items
            .iter()
            .filter_map(|item| ItemOverview::new(item, ItemDurability::Confirmed, &mut budget))
            .collect::<Vec<_>>();
        assert_eq!(
            overviews(&c, session, turn, 0, 3, &mut budget).unwrap(),
            expected
        );
    }

    #[test]
    fn selection_reference_overviews_are_bounded_before_leaving_sqlite() {
        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        let item = ItemId::new();
        let selected = (0..100).map(|_| ItemId::new()).collect::<Vec<_>>();
        let reference = ash_core::Reference::Selection {
            session_id: session,
            items: selected.clone(),
        };
        let body = ItemBody::Message {
            source: MessageSource::Agent {
                source: reference.clone(),
            },
            content: vec![MessageContent::Text {
                text: "hello".into(),
            }],
            submission: None,
            reply_to: Some(reference),
        };
        insert(&c, session, turn, item, 0, &body);
        let mut budget = crate::PAGE_BYTES;
        let values = overviews(&c, session, turn, 0, 1, &mut budget).unwrap();
        assert!(
            matches!(&values[0].body, ItemPreview::Message { source: crate::MessageSourcePreview::Agent { source: crate::ReferencePreview::Selection { items, truncated: true, .. } }, reply_to: Some(crate::ReferencePreview::Selection { items: reply, truncated: true, .. }), has_detail: true, .. } if items == &selected[..32] && reply == &selected[..32])
        );
        let detail = detail(&c, session, item).unwrap();
        assert!(
            matches!(detail.body, ItemDetailBody::Message { reply_to: Some(ash_core::Reference::Selection { items, .. }), .. } if items.len() == 100)
        );
    }
    #[test]
    fn message_preview_caps_content_entries_without_discarding_detail_signal() {
        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        let body = ItemBody::Message {
            source: MessageSource::Assistant,
            content: (0..70)
                .map(|_| MessageContent::Text { text: "x".into() })
                .collect(),
            submission: None,
            reply_to: None,
        };
        insert(&c, session, turn, ItemId::new(), 0, &body);
        let mut budget = crate::PAGE_BYTES;
        let values = overviews(&c, session, turn, 0, 1, &mut budget).unwrap();
        assert!(
            matches!(&values[0].body, ItemPreview::Message { content, has_detail: true, .. } if content.len() == crate::MESSAGE_CONTENT_LIMIT)
        );
    }
    #[test]
    fn history_preserves_each_through_item_boundary_and_limits_statistics() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE branches(id TEXT,session_id TEXT,head TEXT,rowid_ordered INTEGER NOT NULL DEFAULT 0); CREATE TABLE turns(id TEXT,session_id TEXT,branch_id TEXT,created_at TEXT,state TEXT); CREATE TABLE items(id TEXT,session_id TEXT,turn_id TEXT,position INTEGER,body TEXT,kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL); CREATE TABLE session_workspaces(session_id TEXT,project_id TEXT); CREATE TABLE projects(id TEXT,directory TEXT);").unwrap();
        let session = SessionId::new();
        let branch = ash_core::BranchId::new();
        let workspace = ProjectId::new();
        let ancestor = TurnId::new();
        let child = TurnId::new();
        let edge = ItemId::new();
        let finished = |parent| ash_core::TurnState::Finished {
            execution: ash_core::TurnKind::Conversation,
            parent,
            started_at: "a".into(),
            finished_at: "b".into(),
            result: ash_core::TurnResult::Yielded,
            usage: Default::default(),
            consumed_through: None,
        };
        for (turn, state) in [
            (ancestor, finished(None)),
            (
                child,
                finished(Some(ash_core::TurnCursor::ThroughItem {
                    turn_id: ancestor,
                    item_id: edge,
                })),
            ),
        ] {
            c.execute(
                "INSERT INTO turns VALUES(?1,?2,?3,'a',?4)",
                params![
                    turn.to_string(),
                    session.to_string(),
                    branch.to_string(),
                    serde_json::to_string(&state).unwrap()
                ],
            )
            .unwrap();
        }
        let head = ash_core::TurnHead::Fixed {
            cursor: ash_core::TurnCursor::EndOfTurn { turn_id: child },
        };
        c.execute(
            "INSERT INTO branches(id,session_id,head) VALUES(?1,?2,?3)",
            params![
                branch.to_string(),
                session.to_string(),
                serde_json::to_string(&head).unwrap()
            ],
        )
        .unwrap();
        c.execute(
            "INSERT INTO projects VALUES(?1,'/workspace')",
            [workspace.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces VALUES(?1,?2)",
            params![session.to_string(), workspace.to_string()],
        )
        .unwrap();
        insert(
            &c,
            session,
            ancestor,
            edge,
            0,
            &ItemBody::Reasoning {
                text: "visible".into(),
                elapsed_seconds: 0,
            },
        );
        insert(
            &c,
            session,
            ancestor,
            ItemId::new(),
            1,
            &ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "write".into(),
                preview: Default::default(),
                progress: ToolProgress::Preparing {
                    input_text: String::new(),
                },
            },
        );
        insert(
            &c,
            session,
            child,
            ItemId::new(),
            0,
            &ItemBody::Message {
                source: MessageSource::User,
                content: vec![MessageContent::Text {
                    text: "initial".into(),
                }],
                submission: Some(ash_core::Submission {
                    original_branch_id: branch,
                    original_mode: ash_core::InputMode::Followup,
                    queue_order: ash_core::QueueOrder(1),
                    created_at: "a".into(),
                }),
                reply_to: None,
            },
        );
        let answer = ItemId::new();
        insert(
            &c,
            session,
            child,
            answer,
            1,
            &ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Text {
                    text: "middle".into(),
                }],
                submission: None,
                reply_to: None,
            },
        );
        insert(
            &c,
            session,
            child,
            ItemId::new(),
            2,
            &ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "bash".into(),
                preview: Default::default(),
                progress: ToolProgress::Preparing {
                    input_text: "secret".into(),
                },
            },
        );
        // The inherited source has an answer, but the branch ends before it.
        insert(
            &c,
            session,
            ancestor,
            ItemId::new(),
            2,
            &ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Text {
                    text: "not visible here".into(),
                }],
                submission: None,
                reply_to: None,
            },
        );
        let page = history(
            &c,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .unwrap();
        assert_eq!(
            page.items
                .iter()
                .filter(|item| item.turn_id == child)
                .count(),
            1
        );
        assert!(!page.range.messages_complete);
        assert_eq!(page.range.copy_items, [(child, answer)].into());
        let limit = crate::HistoryLimit::new(1).unwrap();
        let head = history(
            &c,
            branch,
            crate::HistoryPosition::Anchor { turn_id: child },
            limit,
        )
        .unwrap();
        assert_eq!(head.range.turn_ids, [child]);
        assert_eq!(head.range.before, Some(child));
        assert_eq!(head.range.after, None);
        assert_eq!(head.range.copy_items, page.range.copy_items);
        let prefix = history(
            &c,
            branch,
            crate::HistoryPosition::Anchor { turn_id: ancestor },
            limit,
        )
        .unwrap();
        assert_eq!(prefix.range.turn_ids, [ancestor]);
        assert_eq!(prefix.range.before, None);
        assert_eq!(prefix.range.after, Some(ancestor));
        assert_eq!(prefix.range.visible_ends, page.range.visible_ends[..1]);
        assert!(!prefix.turns[0].has_output);

        let blank = ItemId::new();
        insert(
            &c,
            session,
            child,
            blank,
            3,
            &ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![
                    MessageContent::Text {
                        text: "earlier in the same message".into(),
                    },
                    MessageContent::Text {
                        text: " \u{2003}\u{feff}".into(),
                    },
                ],
                submission: None,
                reply_to: None,
            },
        );
        let blank_page = history(
            &c,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .unwrap();
        assert!(blank_page.range.copy_items.is_empty());
        assert!(blank_page.items.iter().any(|item| item.id == blank));
        assert!(!blank_page
            .items
            .iter()
            .any(|item| item.turn_id == child && item.position == 1));
        let image = ItemId::new();
        insert(
            &c,
            session,
            child,
            image,
            4,
            &ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Image {
                    media_type: "image/png".into(),
                    data: Default::default(),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            },
        );
        let image_page = history(
            &c,
            branch,
            crate::HistoryPosition::Latest,
            crate::HistoryLimit::default(),
        )
        .unwrap();
        assert!(image_page.range.copy_items.is_empty());
        assert!(image_page.items.iter().any(|item| item.id == image && matches!(&item.body, ItemPreview::Message { content, .. } if matches!(content.as_slice(), [MessageContentView::Image { .. }]))));
        assert!(!image_page.items.iter().any(|item| item.id == blank));
        assert_eq!(
            page.range.visible_ends[0],
            Some(ash_core::TurnCursor::ThroughItem {
                turn_id: ancestor,
                item_id: edge
            })
        );
        assert!(!page.turns[0].has_output);
        assert_eq!(
            page.turns[0].stats,
            Some(TurnStats {
                tool_calls: 0,
                edited_files: Some(0),
                coverage: StatsCoverage::Loaded,
            })
        );
        assert_eq!(
            page.turns[1].stats,
            Some(TurnStats {
                tool_calls: 1,
                edited_files: Some(0),
                coverage: StatsCoverage::Complete,
            })
        );
        assert!(page
            .items
            .iter()
            .all(|item| !matches!(&item.body, ItemPreview::Tool { .. })));
        let last = visible_limit(&c, branch, ancestor).unwrap();
        assert_eq!(last, Some(0));
        let timeline = super::super::timeline::page(
            &c,
            session,
            ancestor,
            crate::ItemPosition::Latest,
            last,
            super::super::timeline::Live {
                items: &[],
                facts: &[],
            },
            (workspace, std::path::Path::new("/workspace")),
        )
        .unwrap();
        assert!(
            matches!(&timeline.rows[..], [crate::TimelineRow::Group { start, end, item_count: 1, stats, .. }] if start.item_id == edge && end.item_id == edge && stats.tool_calls == 0)
        );
    }
    #[test]
    fn has_output_respects_kind_text_and_visible_branch_limit() {
        let c = fixture();
        let s = SessionId::new();
        let t = TurnId::new();
        let message = |source, text: &str| ItemBody::Message {
            source,
            content: vec![MessageContent::Text { text: text.into() }],
            submission: None,
            reply_to: None,
        };
        insert(
            &c,
            s,
            t,
            ItemId::new(),
            0,
            &message(MessageSource::User, "user input"),
        );
        insert(
            &c,
            s,
            t,
            ItemId::new(),
            1,
            &message(MessageSource::Assistant, " \n\u{2003}"),
        );
        assert!(!has_output(&c, s, t, None).unwrap());
        insert(
            &c,
            s,
            t,
            ItemId::new(),
            2,
            &ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Image {
                    media_type: "image/png".into(),
                    data: Default::default(),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            },
        );
        assert!(!has_output(&c, s, t, Some(1)).unwrap());
        assert!(has_output(&c, s, t, Some(2)).unwrap());
        let tool_turn = TurnId::new();
        insert(
            &c,
            s,
            tool_turn,
            ItemId::new(),
            0,
            &ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "tool".into(),
                preview: Default::default(),
                progress: ToolProgress::Preparing {
                    input_text: "secret".into(),
                },
            },
        );
        assert!(has_output(&c, s, tool_turn, None).unwrap());
    }
    #[test]
    fn group_pages_merge_live_and_confirmed_identities_before_applying_limit() {
        let c = fixture();
        let session = SessionId::new();
        let turn = TurnId::new();
        c.execute(
            "INSERT INTO turns VALUES(?1,?2)",
            params![turn.to_string(), session.to_string()],
        )
        .unwrap();
        for position in 0..49 {
            insert(
                &c,
                session,
                turn,
                ItemId::new(),
                position,
                &ItemBody::Reasoning {
                    text: "persisted".into(),
                    elapsed_seconds: 0,
                },
            );
        }
        let temporary = (49..52)
            .map(|position| crate::ItemCursor {
                item_id: ItemId::new(),
                turn_id: turn,
                position,
            })
            .collect::<Vec<_>>();
        let read = |position| {
            let page =
                select_items(&c, session, turn, position, None, &temporary, Some((0, 52))).unwrap();
            let items = materialize_items(page.items, |cursor| {
                Some(ItemOverview {
                    id: cursor.item_id,
                    turn_id: turn,
                    position: cursor.position,
                    durability: ItemDurability::Temporary,
                    body: ItemPreview::Reasoning {
                        text: "live".into(),
                        elapsed_seconds: 0,
                        finished: false,
                    },
                })
            })
            .unwrap();
            crate::ItemPage {
                range: page.range,
                items,
            }
        };
        let page = read(crate::ItemPosition::Latest);
        assert_eq!(page.items.len(), 50);
        assert_eq!(page.items.first().unwrap().position, 2);
        assert_eq!(page.items.last().unwrap().position, 51);
        let before = page.range.before.unwrap();
        let previous = read(crate::ItemPosition::Before { cursor: before });
        assert_eq!(previous.items.len(), 2);
        let duplicate = &temporary[0];
        insert(
            &c,
            session,
            turn,
            duplicate.item_id,
            duplicate.position,
            &ItemBody::Reasoning {
                text: "confirmed".into(),
                elapsed_seconds: 0,
            },
        );
        let page = read(crate::ItemPosition::Latest);
        assert_eq!(
            page.items
                .iter()
                .filter(|item| item.id == duplicate.item_id)
                .count(),
            1
        );
        assert_eq!(
            page.items
                .iter()
                .find(|item| item.id == duplicate.item_id)
                .unwrap()
                .durability,
            ItemDurability::Confirmed
        );
    }
}
