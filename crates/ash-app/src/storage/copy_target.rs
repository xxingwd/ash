//! Read-only copy and truncated-text detail for the flat text Store.
use super::{
    branch, db, id, integer, model_history, position, span, BranchId, BranchScope, Connection,
    InputSlot, ItemId, OptionalExtension, Result, SessionOwner, TextBody, TextPreview,
};
use crate::MessageContentView;
use ash_core::{AppError, MAX_INPUT_BYTES};
use rusqlite::params;
use serde::Serialize;

/// Whitespace ignored when selecting the copyable assistant message.
const COPY_WHITESPACE: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct CopyTarget {
    pub item_id: ItemId,
    pub index: usize,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct MessageDetail {
    pub texts: Vec<MessageDetailText>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct MessageDetailText {
    pub index: usize,
    pub text: String,
}

struct Range {
    owner: BranchId,
    first: i64,
    last: i64,
}

impl Range {
    fn close(&self, c: &Connection, anchor: i64, after: bool) -> Result<Option<i64>> {
        let sql = if after {
            "SELECT MIN(position) FROM branch_marks
             WHERE branch_id=?1 AND position BETWEEN ?2 AND ?3 AND position>?4 AND kind='closed'"
        } else {
            "SELECT MAX(position) FROM branch_marks
             WHERE branch_id=?1 AND position BETWEEN ?2 AND ?3 AND position<?4 AND kind='closed'"
        };
        c.prepare_cached(sql)
            .map_err(db)?
            .query_row(
                params![self.owner.to_string(), self.first, self.last, anchor],
                |r| r.get(0),
            )
            .map_err(db)
    }

    fn responses(
        &self,
        c: &Connection,
        session: &str,
        after: i64,
        before: i64,
    ) -> Result<Vec<i64>> {
        let mut stmt = c
            .prepare_cached(
                "SELECT position FROM items WHERE session_id=?1 AND branch_id=?2
             AND position BETWEEN ?3 AND ?4 AND position>?5 AND position<?6
             AND visibility='private' AND kind IN ('provider_response','provider_erased')
             AND json_extract(body,'$.ends_response')=1 ORDER BY position DESC LIMIT 2",
            )
            .map_err(db)?;
        let rows = stmt
            .query_map(
                params![
                    session,
                    self.owner.to_string(),
                    self.first,
                    self.last,
                    after,
                    before
                ],
                |row| row.get(0),
            )
            .map_err(db)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db)
    }

    fn contains_tool(
        &self,
        c: &Connection,
        session: &str,
        after: i64,
        before: i64,
    ) -> Result<bool> {
        c.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM items WHERE session_id=?1 AND branch_id=?2
             AND position BETWEEN ?3 AND ?4 AND position>?5 AND position<?6
             AND visibility='public' AND kind='tool')",
        )
        .map_err(db)?
        .query_row(
            params![
                session,
                self.owner.to_string(),
                self.first,
                self.last,
                after,
                before
            ],
            |row| row.get(0),
        )
        .map_err(db)
    }

    fn last_text(
        &self,
        c: &Connection,
        session: &str,
        after: i64,
        before: i64,
    ) -> Result<Option<(ItemId, String)>> {
        if self.last <= after || self.first >= before {
            return Ok(None);
        }
        // This Store's assistant codec has exactly one Text slot; user/image
        // messages and non-message output are not candidates. Limit before
        // reading a body so only the authoritative winning text is decoded.
        let mut stmt = c
            .prepare_cached(
                "SELECT id, body FROM items
             WHERE session_id=?1 AND branch_id=?2 AND position BETWEEN ?3 AND ?4
             AND position>?5 AND position<?6 AND kind='message' AND visibility='public'
             AND json_extract(body,'$.source')='assistant' AND json_extract(body,'$.incomplete')=0
             ORDER BY position DESC LIMIT 1",
            )
            .map_err(db)?;
        let mut rows = stmt
            .query(params![
                session,
                self.owner.to_string(),
                self.first,
                self.last,
                after,
                before
            ])
            .map_err(db)?;
        let Some(row) = rows.next().map_err(db)? else {
            return Ok(None);
        };
        let TextBody::Assistant {
            text,
            incomplete: false,
        } = model_history::text_body(row, 1, model_history::MAX_PREFIX_BYTES)?
        else {
            return Err(db("invalid flat copy candidate"));
        };
        Ok(Some((id(row, "id").map_err(db)?, text)))
    }
}

impl SessionOwner {
    pub(crate) fn copy_target(
        &self,
        c: &mut Connection,
        scope: BranchScope,
        anchor: ItemId,
    ) -> Result<Option<CopyTarget>> {
        self.check_scope(scope)?;
        self.publication.check_valid()?;
        let tx = c.transaction().map_err(db)?;
        let selected = branch(&tx, scope)?;
        let session = scope.session_id.to_string();
        let (owner, at) = tx
            .query_row(
                "SELECT branch_id,position FROM items
             WHERE id=?1 AND session_id=?2 AND visibility='public' AND position IS NOT NULL",
                params![anchor.to_string(), session],
                |r| Ok((id::<BranchId>(r, "branch_id")?, position(r, "position")?)),
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::NotFound)?;
        let at = at
            .filter(|at| Some(*at) <= selected.history_head)
            .ok_or(AppError::NotFound)?;
        let mut cut = selected.head.ok_or(AppError::NotFound)?;
        let anchor = integer(at.get())?;
        let mut ranges = Vec::new();
        let mut visible = false;
        let mut end = None;
        let mut start = 0;
        loop {
            let current = span(&tx, scope, cut)?;
            let range = Range {
                owner: current.owner,
                first: integer(current.first.get())?,
                last: integer(cut.position.get())?,
            };
            if !visible && range.last < anchor {
                return Err(AppError::NotFound.into());
            }
            if range.last > anchor {
                if let Some(close) = range.close(&tx, anchor, true)? {
                    // Closer to the anchor. None of the newer ranges can contribute now.
                    end = Some(close);
                    ranges.clear();
                }
            }
            if !visible && range.first <= anchor {
                if range.owner != owner {
                    return Err(AppError::NotFound.into());
                }
                visible = true;
                if end.is_none() {
                    return Ok(None); // A committed Item is not a close boundary.
                }
            }
            if visible && range.first < anchor {
                if let Some(close) = range.close(&tx, anchor, false)? {
                    start = close;
                    ranges.push(range);
                    break;
                }
            }
            if end.is_some() {
                ranges.push(range);
            }
            let Some(parent) = current.parent else { break };
            cut = parent;
        }
        if !visible {
            return Err(AppError::NotFound.into());
        }
        let end = end.ok_or_else(|| db("missing close for flat copy window"))?;
        let mut ends = Vec::with_capacity(2);
        for range in &ranges {
            ends.extend(range.responses(&tx, &session, start, end)?);
            if ends.len() >= 2 {
                break;
            }
        }
        let Some(&last_response) = ends.first() else {
            return Ok(None);
        };
        let previous_response = ends.get(1).copied().unwrap_or(start);
        // A tool-bearing response isn't the answer, even if it emitted text.
        for range in &ranges {
            if range.contains_tool(&tx, &session, previous_response, end)? {
                return Ok(None);
            }
        }
        for range in ranges {
            if let Some((item_id, text)) =
                range.last_text(&tx, &session, previous_response, last_response)?
            {
                // Blank is a fact about the winning slot, not a predicate for
                // finding a different winner. Match the client trim policy.
                return Ok((!text
                    .trim_matches(|c| COPY_WHITESPACE.contains(c))
                    .is_empty())
                .then_some(CopyTarget { item_id, index: 0 }));
            }
        }
        Ok(None)
    }
}

/// Called by `item_detail` only for a committed message that passed its selected
/// scope, public position and exact owner/range check.
pub(super) fn message_detail(c: &Connection, item: &str) -> Result<Option<MessageDetail>> {
    let mut stmt = c
        .prepare_cached("SELECT preview, body FROM items WHERE id=?1")
        .map_err(db)?;
    let mut rows = stmt.query([item]).map_err(db)?;
    let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
    let raw = row.get_ref(0).and_then(|v| Ok(v.as_str()?)).map_err(db)?;
    // JSON can use six bytes for one escaped byte. Use the Store's existing
    // message body budget before decoding the preview as well as the body.
    if raw.len() > 6 * model_history::MAX_PREFIX_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    let (prefix, incomplete) = match serde_json::from_str(raw).map_err(db)? {
        TextPreview::Assistant {
            text,
            truncated: true,
            incomplete,
        } => (text, incomplete),
        TextPreview::User {
            content,
            submission,
        }
        | TextPreview::Agent {
            content,
            submission,
            ..
        }
        | TextPreview::AgentFinished {
            content,
            submission,
            ..
        }
        | TextPreview::ScheduledTask {
            content,
            submission,
            ..
        } => {
            let truncated = content.iter().any(|part| {
                matches!(
                    part,
                    MessageContentView::Text {
                        truncated: true,
                        ..
                    }
                )
            });
            if !truncated {
                return Ok(None);
            }
            let (_, saved, slots) = model_history::text_body(row, 1, MAX_INPUT_BYTES)?
                .into_input()
                .ok_or_else(|| db("input preview does not match message body"))?;
            if saved != submission || slots.len() != content.len() {
                return Err(db("input preview does not match message body"));
            }
            let mut total = 0;
            let mut texts = Vec::new();
            for (index, (preview, slot)) in content.into_iter().zip(slots).enumerate() {
                match (preview, slot) {
                    (
                        MessageContentView::Text {
                            text: prefix,
                            truncated,
                        },
                        InputSlot::Text { text },
                    ) if text.starts_with(&prefix) && truncated == (prefix.len() < text.len()) => {
                        total += text.len();
                        if truncated {
                            texts.push(MessageDetailText { index, text });
                        }
                    }
                    (
                        MessageContentView::Image {
                            media_type: preview,
                            ..
                        },
                        InputSlot::Image { media_type },
                    ) if preview == media_type => {}
                    _ => return Err(db("input preview does not match message body")),
                }
            }
            if total > MAX_INPUT_BYTES {
                return Err(AppError::PayloadTooLarge.into());
            }
            return Ok(Some(MessageDetail { texts }));
        }
        TextPreview::Assistant { .. } => return Ok(None),
    };
    let TextBody::Assistant {
        text,
        incomplete: stored_incomplete,
    } = model_history::text_body(row, 1, model_history::MAX_PREFIX_BYTES)?
    else {
        return Err(db("truncated assistant preview has no assistant body"));
    };
    if text.len() > model_history::MAX_PREFIX_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    if incomplete != stored_incomplete || !text.starts_with(&prefix) || text.len() <= prefix.len() {
        return Err(db(
            "truncated assistant preview does not match a longer body",
        ));
    }
    Ok(Some(MessageDetail {
        texts: vec![MessageDetailText { index: 0, text }],
    }))
}

#[cfg(test)]
#[path = "copy_target_tests.rs"]
mod tests;
