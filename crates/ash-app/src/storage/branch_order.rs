//! Derived proof that a branch's owned execution turns form one rowid-ordered chain.
use super::{db, decode, id, natural, query, turns::turn_row, Result};
use ash_core::{AppError, BranchId, SessionId, Turn, TurnCursor, TurnHead, TurnId, TurnState};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;

pub(super) fn endpoint(head: Option<&TurnHead>) -> Option<TurnCursor> {
    head.map(|head| match head {
        TurnHead::Running { turn_id } => TurnCursor::EndOfTurn { turn_id: *turn_id },
        TurnHead::Fixed { cursor } => *cursor,
    })
}
fn parent(state: &TurnState) -> Option<Option<TurnCursor>> {
    match state {
        TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => Some(*parent),
        _ => None,
    }
}
/// Walk exact read ancestry one cursor at a time. Callers decide which facts
/// to validate at each cursor and can stop without following its parent.
pub(super) struct ReadAncestry {
    next: Option<TurnCursor>,
    seen: HashSet<TurnId>,
}

impl ReadAncestry {
    pub(super) fn new(next: Option<TurnCursor>) -> Self {
        Self {
            next,
            seen: HashSet::new(),
        }
    }

    pub(super) fn step(&mut self) -> Result<Option<(TurnId, TurnCursor)>> {
        let Some(cursor) = self.next.take() else {
            return Ok(None);
        };
        let turn_id = match cursor {
            TurnCursor::EndOfTurn { turn_id } | TurnCursor::ThroughItem { turn_id, .. } => turn_id,
        };
        if !self.seen.insert(turn_id) {
            return Err(AppError::Conflict.into());
        }
        Ok(Some((turn_id, cursor)))
    }

    pub(super) fn follow(&mut self, state: &TurnState) -> Result<()> {
        self.next = parent(state).ok_or(AppError::Conflict)?;
        Ok(())
    }

    pub(super) fn into_visited(self) -> HashSet<TurnId> {
        self.seen
    }
}

fn save(c: &Connection, branch: BranchId, ordered: bool) -> Result<()> {
    c.execute(
        "UPDATE branches SET rowid_ordered=?2 WHERE id=?1",
        params![branch.to_string(), ordered],
    )
    .map_err(db)?;
    Ok(())
}

/// Re-prove the complete owned chain; nonconforming valid history is simply unoptimized.
pub(crate) fn refresh_in(c: &Connection, branch: BranchId) -> Result<()> {
    let (session, fork, head): (SessionId, Option<TurnCursor>, Option<TurnHead>) = c
        .query_row(
            "SELECT session_id,fork,head FROM branches WHERE id=?1",
            [branch.to_string()],
            |r| {
                Ok((
                    id(r, "session_id")?,
                    r.get::<_, Option<String>>("fork")?
                        .map(decode)
                        .transpose()?,
                    r.get::<_, Option<String>>("head")?
                        .map(decode)
                        .transpose()?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let mut stmt = c.prepare("SELECT id,state FROM turns WHERE session_id=?1 AND branch_id=?2 AND state_kind IN ('running','finished') ORDER BY rowid").map_err(db)?;
    let rows = stmt
        .query_map(params![session.to_string(), branch.to_string()], |r| {
            Ok((
                id::<TurnId>(r, "id")?,
                decode::<TurnState>(r.get("state")?)?,
            ))
        })
        .map_err(db)?;
    let mut previous = fork;
    let mut last = None;
    let mut ordered = true;
    for row in rows {
        let (turn, state) = row.map_err(db)?;
        if parent(&state) != Some(previous) {
            ordered = false;
        }
        previous = Some(TurnCursor::EndOfTurn { turn_id: turn });
        last = Some(turn);
    }
    let end = endpoint(head.as_ref());
    ordered &= match last {
        None => end == fork,
        Some(last) => {
            matches!(end, Some(TurnCursor::EndOfTurn { turn_id } | TurnCursor::ThroughItem { turn_id, .. }) if turn_id == last)
        }
    };
    save(c, branch, ordered)
}

/// Update the proof after one turn enters execution and the branch head is updated.
pub(crate) fn advance_in(c: &Connection, turn: TurnId) -> Result<()> {
    let (session, branch, sequence, state): (SessionId, BranchId, i64, TurnState) = c
        .query_row(
            "SELECT session_id,branch_id,rowid,state FROM turns WHERE id=?1",
            [turn.to_string()],
            |r| {
                Ok((
                    id(r, "session_id")?,
                    id(r, "branch_id")?,
                    r.get("rowid")?,
                    decode(r.get("state")?)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let (fork, head, ordered): (Option<TurnCursor>, Option<TurnHead>, bool) = c
        .query_row(
            "SELECT fork,head,rowid_ordered FROM branches WHERE id=?1",
            [branch.to_string()],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.map(decode).transpose()?,
                    r.get::<_, Option<String>>(1)?.map(decode).transpose()?,
                    r.get(2)?,
                ))
            },
        )
        .map_err(db)?;
    let mut previous: Option<(TurnId, i64)> = None;
    for kind in ["running", "finished"] {
        let candidate: Option<(TurnId,i64)> = c.query_row(
            "SELECT id,rowid FROM turns INDEXED BY turns_branch_state WHERE session_id=?1 AND branch_id=?2 AND state_kind=?3 AND id<>?4 ORDER BY rowid DESC LIMIT 1",params![session.to_string(),branch.to_string(),kind,turn.to_string()],
            |r|Ok((id(r,"id")?,r.get(1)?))
        ).optional().map_err(db)?;
        if candidate
            .as_ref()
            .is_some_and(|(_, sequence)| previous.as_ref().is_none_or(|(_, old)| sequence > old))
        {
            previous = candidate;
        }
    }
    let current_head = matches!(endpoint(head.as_ref()), Some(TurnCursor::EndOfTurn { turn_id } | TurnCursor::ThroughItem { turn_id, .. }) if turn_id == turn);
    let valid = match previous {
        None => parent(&state) == Some(fork),
        Some((previous, previous_sequence)) => {
            ordered
                && previous_sequence < sequence
                && parent(&state) == Some(Some(TurnCursor::EndOfTurn { turn_id: previous }))
        }
    };
    save(c, branch, current_head && valid)
}

/// An execution prefix within one owning branch, in rowid order only within that branch.
pub(super) struct OrderedSegment {
    pub owner: BranchId,
    pub upper: i64,
    end: TurnCursor,
    last: Option<u64>,
}

impl OrderedSegment {
    fn end_turn(&self) -> TurnId {
        match self.end {
            TurnCursor::EndOfTurn { turn_id } | TurnCursor::ThroughItem { turn_id, .. } => turn_id,
        }
    }

    pub fn cursor_for(&self, turn_id: TurnId) -> TurnCursor {
        if turn_id == self.end_turn() {
            self.end
        } else {
            TurnCursor::EndOfTurn { turn_id }
        }
    }

    pub fn last_for(&self, turn_id: TurnId) -> Option<u64> {
        if turn_id == self.end_turn() {
            self.last
        } else {
            None
        }
    }

    pub fn turns_before(
        &self,
        c: &Connection,
        session: SessionId,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<(Turn, i64)>> {
        let upper = match before {
            Some(seq) => match seq.checked_sub(1) {
                Some(seq) => self.upper.min(seq),
                None => return Ok(Vec::new()),
            },
            None => self.upper,
        };
        let mut rows = Vec::new();
        // Separate seeks use the state_kind/rowid index without scanning queued rows.
        for kind in ["running", "finished"] {
            rows.extend(query(c, "SELECT rowid AS sequence,id,session_id,branch_id,created_at,state FROM turns INDEXED BY turns_branch_state WHERE session_id=?1 AND branch_id=?2 AND state_kind=?3 AND rowid<=?4 ORDER BY rowid DESC LIMIT ?5",
                params![session.to_string(), self.owner.to_string(), kind, upper, limit as i64],
                |r| Ok((turn_row(r)?, r.get::<_, i64>("sequence")?)),
            )?);
        }
        rows.sort_unstable_by_key(|(_, sequence)| std::cmp::Reverse(*sequence));
        rows.truncate(limit);
        Ok(rows)
    }
}

/// Follow proven execution segments from newest to oldest, preserving each fork endpoint.
/// An unproven or repeated owner needs the caller's exact ancestry walk.
pub(super) fn ordered_segments(
    c: &Connection,
    session: SessionId,
    mut next: Option<TurnCursor>,
) -> Result<Option<Vec<OrderedSegment>>> {
    let mut segments = Vec::new();
    let mut owners = HashSet::new();
    while let Some(end) = next {
        let turn = match end {
            TurnCursor::EndOfTurn { turn_id } | TurnCursor::ThroughItem { turn_id, .. } => turn_id,
        };
        let (owner, upper): (BranchId, i64) = c.query_row(
            "SELECT branch_id,rowid FROM turns WHERE id=?1 AND session_id=?2 AND state_kind IN ('running','finished')",
            params![turn.to_string(), session.to_string()], |r| Ok((id(r, "branch_id")?, r.get("rowid")?)),
        ).optional().map_err(db)?.ok_or(AppError::Conflict)?;
        if !owners.insert(owner) {
            return Ok(None);
        }
        let (fork, ordered): (Option<TurnCursor>, bool) = c
            .query_row(
                "SELECT fork,rowid_ordered FROM branches WHERE id=?1 AND session_id=?2",
                params![owner.to_string(), session.to_string()],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?.map(decode).transpose()?,
                        r.get(1)?,
                    ))
                },
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::Conflict)?;
        if !ordered {
            return Ok(None);
        }
        let last = item_end_position(c, session, end)?;
        segments.push(OrderedSegment {
            owner,
            upper,
            end,
            last,
        });
        next = fork;
    }
    Ok(Some(segments))
}

pub(super) fn item_end_position(
    c: &Connection,
    session: SessionId,
    end: TurnCursor,
) -> Result<Option<u64>> {
    let TurnCursor::ThroughItem { turn_id, item_id } = end else {
        return Ok(None);
    };
    c.query_row(
        "SELECT position FROM items WHERE id=?1 AND turn_id=?2 AND session_id=?3",
        params![
            item_id.to_string(),
            turn_id.to_string(),
            session.to_string()
        ],
        |r| natural(r, "position"),
    )
    .optional()
    .map_err(db)?
    .map(Some)
    .ok_or_else(|| AppError::Conflict.into())
}
