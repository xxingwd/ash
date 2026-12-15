//! A presentation boundary is the first public Item after a visible close.
use super::{
    db, integer, params, span, BranchId, BranchScope, Connection, Cut, OptionalExtension, Position,
    Result,
};

/// With `before` set, exclude the Item itself. For a pending append, read the
/// current private head inclusively: it may itself be the closing mark.
pub(super) fn after_close(
    c: &Connection,
    scope: BranchScope,
    cut: Option<Cut>,
    before: Option<Position>,
) -> Result<bool> {
    Ok(close_before(c, scope, cut, before)?.is_some())
}

pub(super) struct Close {
    pub elapsed_ms: Option<u64>,
}

pub(super) fn close_before(
    c: &Connection,
    scope: BranchScope,
    mut cut: Option<Cut>,
    before: Option<Position>,
) -> Result<Option<Close>> {
    let session = scope.session_id.to_string();
    // Separate ordered seeks preserve the bounded (owner, position) lookups.
    // Private Items and non-closing marks cannot prove a presentation boundary.
    let mut previous = c
        .prepare_cached(
            "SELECT
            (SELECT position FROM items WHERE branch_id=?1 AND session_id=?2
                AND position BETWEEN ?3 AND ?4 AND visibility='public'
                ORDER BY position DESC LIMIT 1),
            (SELECT position FROM branch_marks WHERE branch_id=?1
                AND position BETWEEN ?3 AND ?4 AND kind='closed'
                ORDER BY position DESC LIMIT 1)",
        )
        .map_err(db)?;
    while let Some(bound) = cut {
        let range = span(c, scope, bound)?;
        let lower = range.first.get();
        let upper = before.map_or(bound.position.get(), |before| {
            bound.position.get().min(before.get() - 1)
        });
        if lower <= upper {
            let (item, close) = previous
                .query_row(
                    params![
                        range.owner.to_string(),
                        session,
                        integer(lower)?,
                        integer(upper)?
                    ],
                    |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
                )
                .map_err(db)?;
            if item.is_some() || close.is_some() {
                let Some(close) = close.filter(|at| Some(*at) > item) else {
                    return Ok(None);
                };
                return read_close(c, range.owner, close);
            }
        }
        cut = range.parent;
    }
    Ok(None)
}

pub(super) fn read_close(c: &Connection, owner: BranchId, position: i64) -> Result<Option<Close>> {
    let value = c.query_row(
        "SELECT elapsed_ms FROM branch_marks WHERE branch_id=?1 AND position=?2 AND kind='closed'",
        params![owner.to_string(), position],
        |row| row.get::<_, Option<i64>>(0),
    ).optional().map_err(db)?;
    value
        .map(|elapsed| {
            Ok(Close {
                elapsed_ms: elapsed.map(u64::try_from).transpose().map_err(db)?,
            })
        })
        .transpose()
}

#[cfg(test)]
#[path = "history_boundaries_tests.rs"]
mod tests;
