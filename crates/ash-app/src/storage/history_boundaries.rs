//! A presentation boundary is the first public Item after a visible close.
use super::{
    db, integer, params, position, span, BranchId, BranchScope, Connection, Cut, HistoryItem,
    OptionalExtension, Position, Result, Span,
};

pub(super) fn after_close(c: &Connection, scope: BranchScope, cut: Option<Cut>) -> Result<bool> {
    let Some(cut) = cut else { return Ok(false) };
    Ok(close_before(c, scope, span(c, scope, cut)?, cut.position.get())?.is_some())
}

/// Items arrive in ascending order within a single visible span. Only the first
/// predecessor can be outside the page, possibly on an inherited branch.
pub(super) fn project<'a>(
    c: &Connection,
    scope: BranchScope,
    range: Span,
    mut items: impl DoubleEndedIterator<Item = &'a mut HistoryItem>,
    elapsed: &mut Vec<(Position, u64)>,
) -> Result<()> {
    let Some(first) = items.next() else {
        return Ok(());
    };
    let start = first.position().get();
    if let Some(close) = close_before(c, scope, range, start - 1)? {
        *first.break_before_mut() = true;
        elapsed.extend(close.elapsed_ms.map(|ms| (first.position(), ms)));
    }
    let Some(last) = items.next_back() else {
        return Ok(());
    };
    let mut stmt = c
        .prepare_cached(
            "SELECT position, elapsed_ms FROM branch_marks WHERE branch_id=?1 AND kind='closed'
         AND position > ?2 AND position < ?3 ORDER BY position",
        )
        .map_err(db)?;
    let mut closes = stmt
        .query_map(
            params![
                range.owner.to_string(),
                integer(start)?,
                integer(last.position().get())?
            ],
            |row| {
                Ok((
                    super::natural(row, "position")?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            },
        )
        .map_err(db)?;
    let mut next = closes.next().transpose().map_err(db)?;
    for item in items.chain(std::iter::once(last)) {
        let position = item.position();
        let mut duration = None;
        while let Some((_, ms)) = next.filter(|(at, _)| *at < position.get()) {
            *item.break_before_mut() = true;
            duration = ms.map(u64::try_from).transpose().map_err(db)?;
            next = closes.next().transpose().map_err(db)?;
        }
        elapsed.extend(duration.map(|ms| (position, ms)));
    }
    Ok(())
}

pub(super) struct Close {
    pub elapsed_ms: Option<u64>,
}

/// Last public item and close in one visible range. The two ordered seeks
/// stay bounded by the inherited cut, even if the writer continued later.
pub(super) fn previous(
    c: &Connection,
    scope: BranchScope,
    range: Span,
    upper: u64,
) -> Result<(Option<Position>, Option<Position>)> {
    if upper < range.first.get() {
        return Ok((None, None));
    }
    c.prepare_cached(
        "SELECT
         (SELECT position FROM items WHERE branch_id=?1 AND session_id=?2
            AND position BETWEEN ?3 AND ?4 AND visibility='public'
            ORDER BY position DESC LIMIT 1) AS item,
         (SELECT position FROM branch_marks WHERE branch_id=?1
            AND position BETWEEN ?3 AND ?4 AND kind='closed'
            ORDER BY position DESC LIMIT 1) AS closed",
    )
    .map_err(db)?
    .query_row(
        params![
            range.owner.to_string(),
            scope.session_id.to_string(),
            integer(range.first.get())?,
            integer(upper)?
        ],
        |r| Ok((position(r, "item")?, position(r, "closed")?)),
    )
    .map_err(db)
}

fn close_before(
    c: &Connection,
    scope: BranchScope,
    mut range: Span,
    mut upper: u64,
) -> Result<Option<Close>> {
    loop {
        let (item, close) = previous(c, scope, range, upper)?;
        if let Some(at) = close.filter(|at| Some(*at) > item) {
            return read_close(c, range.owner, integer(at.get())?);
        }
        if item.is_some() {
            return Ok(None);
        }
        let Some(parent) = range.parent(c, scope)? else {
            return Ok(None);
        };
        range = parent;
        upper = range.cut.position.get();
    }
}

/// Walk back from the selected head to the anchor. Keep only the path
/// from the nearest subsequent close through the anchor's span, newest first.
pub(super) fn closed_ranges(
    c: &Connection,
    scope: BranchScope,
    head: Option<Cut>,
    owner: BranchId,
    at: Position,
) -> Result<Vec<Span>> {
    use ash_core::AppError;
    let mut current = span(c, scope, head.ok_or(AppError::NotFound)?)?;
    let mut ranges = Vec::new();
    let mut next = c
        .prepare_cached(
            "SELECT MIN(position) AS closed FROM branch_marks WHERE branch_id=?1
         AND position BETWEEN ?2 AND ?3 AND position>?4 AND kind='closed'",
        )
        .map_err(db)?;
    while current.cut.position >= at {
        let close = next
            .query_row(
                params![
                    current.owner.to_string(),
                    integer(current.first.get())?,
                    integer(current.cut.position.get())?,
                    integer(at.get())?
                ],
                |r| position(r, "closed"),
            )
            .map_err(db)?;
        if let Some(position) = close {
            current.cut.position = position;
            ranges.clear();
        }
        if close.is_some() || !ranges.is_empty() {
            ranges.push(current);
        }
        if current.first <= at {
            if current.owner != owner {
                break;
            }
            return Ok(ranges);
        }
        let Some(parent) = current.parent(c, scope)? else {
            break;
        };
        current = parent;
    }
    Err(AppError::NotFound.into())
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
