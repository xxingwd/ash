//! Derived proof that a branch's owned execution turns form one rowid-ordered chain.
use super::{db, decode, id, Result};
use ash_core::{AppError, BranchId, SessionId, TurnCursor, TurnHead, TurnId, TurnState};
use rusqlite::{params, Connection, OptionalExtension};

fn endpoint(head: Option<&TurnHead>) -> Option<TurnCursor> {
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
