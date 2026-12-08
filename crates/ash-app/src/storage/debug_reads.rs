//! Metadata-only debug index over target turns; item bodies remain separately paged.
use super::{branch_order, db, decode, id, natural, turn_reads, turns::turn_row, Result};
#[cfg(test)]
use ash_core::ProjectId;
use ash_core::{AppError, BranchId, SessionId, Turn, TurnCursor, TurnHead, TurnId, TurnState};
use rusqlite::{params, Connection, OptionalExtension};
use std::{collections::HashMap, sync::Arc};

type DebugRows = Vec<(Turn, Option<TurnCursor>, i64)>;

fn turn(c: &Connection, session: SessionId, turn: TurnId) -> Result<Turn> {
    c.query_row(
        "SELECT id,session_id,branch_id,created_at,state FROM turns WHERE session_id=?1 AND id=?2",
        params![session.to_string(), turn.to_string()],
        turn_row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}

// A proven branch segment is a contiguous execution chain in insertion order.
// Non-monotonic or otherwise unproven segments use the exact path walker instead.
fn fast_branch_turns(
    c: &Connection,
    session: SessionId,
    branch: BranchId,
    before: Option<TurnId>,
) -> Result<Option<DebugRows>> {
    let (head, ordered): (Option<TurnHead>, bool) = c
        .query_row(
            "SELECT head,rowid_ordered FROM branches WHERE id=?1 AND session_id=?2",
            params![branch.to_string(), session.to_string()],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.map(decode).transpose()?,
                    r.get(1)?,
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if !ordered {
        return Ok(None);
    }
    let edge: Option<(BranchId, i64, String)> = before
        .map(|edge_id| {
            c.query_row(
                "SELECT branch_id,rowid,state_kind FROM turns WHERE id=?1 AND session_id=?2",
                params![edge_id.to_string(), session.to_string()],
                |r| Ok((id(r, "branch_id")?, r.get("rowid")?, r.get("state_kind")?)),
            )
            .optional()
            .map_err(db)?
            .ok_or_else(|| ash_core::AshError::from(AppError::NotFound))
        })
        .transpose()?;
    let boundary = edge.as_ref().map_or(i64::MAX, |(_, sequence, _)| *sequence);
    let mut edge_visible = before.is_none()
        || edge.as_ref().is_some_and(|(owner, _, kind)| {
            *owner == branch && matches!(kind.as_str(), "pending" | "withdrawn")
        });
    let mut result = Vec::new();
    let Some(segments) =
        branch_order::ordered_segments(c, session, branch_order::endpoint(head.as_ref()))?
    else {
        return Ok(None);
    };
    for segment in segments {
        if edge.as_ref().is_some_and(|(owner, seq, kind)| {
            *owner == segment.owner
                && *seq <= segment.upper
                && matches!(kind.as_str(), "running" | "finished")
        }) {
            edge_visible = true;
        }
        result.extend(
            segment
                .turns_before(c, session, Some(boundary), crate::HISTORY_LIMIT + 1)?
                .into_iter()
                .map(|(turn, sequence)| {
                    let end = segment.cursor_for(turn.id);
                    (turn, Some(end), sequence)
                }),
        );
    }
    if !edge_visible {
        return Err(AppError::NotFound.into());
    }
    finish_branch_rows(c, session, branch, boundary, result, |_| true).map(Some)
}

fn finish_branch_rows(
    c: &Connection,
    session: SessionId,
    branch: BranchId,
    boundary: i64,
    mut result: DebugRows,
    mut include: impl FnMut(TurnId) -> bool,
) -> Result<DebugRows> {
    for kind in ["pending", "withdrawn"] {
        let mut stmt=c.prepare("SELECT rowid AS sequence,id,session_id,branch_id,created_at,state FROM turns INDEXED BY turns_branch_state WHERE session_id=?1 AND branch_id=?2 AND state_kind=?3 AND rowid<?4 ORDER BY rowid DESC LIMIT ?5").map_err(db)?;
        let rows = stmt
            .query_map(
                params![
                    session.to_string(),
                    branch.to_string(),
                    kind,
                    boundary,
                    (crate::HISTORY_LIMIT + 1) as i64
                ],
                |r| Ok((turn_row(r)?, r.get::<_, i64>("sequence")?)),
            )
            .map_err(db)?;
        for row in rows {
            let (turn, sequence) = row.map_err(db)?;
            if !include(turn.id) {
                continue;
            }
            let first = match &turn.state {
                TurnState::Pending { first_item } | TurnState::Withdrawn { first_item, .. } => {
                    *first_item
                }
                _ => return Err(AppError::Conflict.into()),
            };
            let cursor = TurnCursor::ThroughItem {
                turn_id: turn.id,
                item_id: first,
            };
            result.push((turn, Some(cursor), sequence));
        }
    }
    result.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.2));
    result.truncate(crate::HISTORY_LIMIT + 1);
    Ok(result)
}

fn branch_turns(
    c: &Connection,
    session: SessionId,
    branch: BranchId,
    before: Option<TurnId>,
) -> Result<DebugRows> {
    if let Some(page) = fast_branch_turns(c, session, branch, before)? {
        return Ok(page);
    }
    let head: Option<TurnHead> = c
        .query_row(
            "SELECT head FROM branches WHERE id=?1 AND session_id=?2",
            params![branch.to_string(), session.to_string()],
            |r| r.get::<_, Option<String>>(0)?.map(decode).transpose(),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let boundary: i64 = match before {
        Some(id) => c
            .query_row(
                "SELECT rowid FROM turns WHERE id=?1 AND session_id=?2",
                params![id.to_string(), session.to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?
            .ok_or(AppError::NotFound)?,
        None => i64::MAX,
    };
    let queue_boundary = if let Some(id) = before {
        c.query_row("SELECT EXISTS(SELECT 1 FROM turns WHERE id=?1 AND session_id=?2 AND branch_id=?3 AND state_kind IN ('pending','withdrawn'))",params![id.to_string(),session.to_string(),branch.to_string()],|r|r.get::<_,bool>(0)).map_err(db)?
    } else {
        true
    };
    let mut ancestry = branch_order::ReadAncestry::new(branch_order::endpoint(head.as_ref()));
    let mut result = Vec::new();
    while let Some((turn_id, cursor)) = ancestry.step()? {
        let current = turn(c, session, turn_id)?;
        // This also validates that an endpoint belongs to its turn.
        if let TurnCursor::ThroughItem { item_id, .. } = cursor {
            let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE session_id=?1 AND turn_id=?2 AND id=?3)",params![session.to_string(),turn_id.to_string(),item_id.to_string()],|r|r.get(0)).map_err(db)?;
            if !exists {
                return Err(AppError::Conflict.into());
            }
        }
        ancestry.follow(&current.state)?;
        let sequence: i64 = c
            .query_row(
                "SELECT rowid FROM turns WHERE id=?1 AND session_id=?2",
                params![turn_id.to_string(), session.to_string()],
                |r| r.get(0),
            )
            .map_err(db)?;
        if sequence < boundary {
            result.push((current, Some(cursor), sequence));
            result.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.2));
            result.truncate(crate::HISTORY_LIMIT + 1);
        }
    }
    let mut seen = ancestry.into_visited();
    if !queue_boundary && !before.is_some_and(|id| seen.contains(&id)) {
        return Err(AppError::NotFound.into());
    }
    finish_branch_rows(c, session, branch, boundary, result, |id| seen.insert(id))
}

/// Indexes session facts without loading provider data, images, or full item bodies.
pub(crate) fn history(
    c: &Connection,
    session: SessionId,
    branch: Option<BranchId>,
    before: Option<TurnId>,
) -> Result<crate::DebugTurnPage> {
    let mut rows: Vec<(Turn, Option<TurnCursor>)> = if let Some(branch) = branch {
        branch_turns(c, session, branch, before)?
            .into_iter()
            .map(|(turn, end, _)| (turn, end))
            .collect()
    } else {
        let boundary: i64 = match before {
            Some(id) => c
                .query_row(
                    "SELECT rowid FROM turns WHERE session_id=?1 AND id=?2",
                    params![session.to_string(), id.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db)?
                .ok_or(AppError::NotFound)?,
            None => {
                let exists = c
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
                        [session.to_string()],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(db)?;
                if !exists {
                    return Err(AppError::NotFound.into());
                }
                i64::MAX
            }
        };
        let mut statement = c.prepare("SELECT id,session_id,branch_id,created_at,state FROM turns INDEXED BY turns_session_order WHERE session_id=?1 AND rowid<?2 ORDER BY rowid DESC LIMIT ?3").map_err(db)?;
        let rows = statement
            .query_map(
                params![
                    session.to_string(),
                    boundary,
                    (crate::HISTORY_LIMIT + 1) as i64
                ],
                turn_row,
            )
            .map_err(db)?;
        rows.map(|row| row.map(|turn| (turn, None)).map_err(db))
            .collect::<Result<Vec<_>>>()?
    };
    let more = rows.len() > crate::HISTORY_LIMIT;
    rows.truncate(crate::HISTORY_LIMIT);
    let before = if more {
        rows.last().map(|(turn, _)| turn.id)
    } else {
        None
    };
    let (workspace, root) = super::workspaces::stats_workspace(c, session)?;
    let mut limits = HashMap::new();
    for (turn, end) in &rows {
        let last = match end {
            Some(TurnCursor::ThroughItem { item_id, .. }) => Some(
                c.query_row(
                    "SELECT position FROM items WHERE id=?1 AND turn_id=?2 AND session_id=?3",
                    params![
                        item_id.to_string(),
                        turn.id.to_string(),
                        session.to_string()
                    ],
                    |r| natural(r, "position"),
                )
                .map_err(db)?,
            ),
            _ => None,
        };
        limits.insert(turn.id, last);
    }
    let selected = rows
        .iter()
        .map(|(turn, _)| (turn.id, limits[&turn.id]))
        .collect::<Vec<_>>();
    let mut stats = turn_reads::stats(c, workspace, &root, &selected)?;
    let mut budget = crate::PAGE_BYTES;
    let per_item = (crate::PAGE_BYTES / crate::HISTORY_LIMIT).min(crate::MESSAGE_TEXT_BYTES);
    let mut turns = Vec::with_capacity(rows.len());
    for (turn, visible_end) in rows {
        let last = limits[&turn.id]
            .map(|v| i64::try_from(v).map_err(db))
            .transpose()?;
        let (count, first): (u64,Option<i64>) = c.query_row("SELECT count(*) AS count,min(CASE WHEN kind='message' AND json_extract(body,'$.source.kind')<>'assistant' THEN position END) FROM items WHERE session_id=?1 AND turn_id=?2 AND (?3 IS NULL OR position<=?3)",params![session.to_string(),turn.id.to_string(),last],|r|Ok((natural(r,"count")?,r.get(1)?))).map_err(db)?;
        let input = if let Some(position) = first {
            let position = u64::try_from(position).map_err(db)?;
            let mut allowed = budget.min(per_item);
            let original = allowed;
            let item =
                turn_reads::overviews(c, session, turn.id, position, position + 1, &mut allowed)?
                    .into_iter()
                    .next();
            budget -= original - allowed;
            item
        } else {
            None
        };
        let turn_stats = stats
            .remove(&turn.id)
            .ok_or_else(|| db("missing debug statistics"))?;
        turns.push(crate::DebugTurn {
            turn: Arc::new(crate::TurnView::new(
                &turn,
                turn_reads::has_output(c, session, turn.id, limits[&turn.id])?,
            )),
            stats: turn_stats,
            visible_end,
            item_count: count,
            input,
        });
    }
    Ok(crate::DebugTurnPage {
        branch_id: branch,
        turns,
        before,
    })
}

/// Authorize a debug turn in the requested session and return its inclusive position limit.
pub(crate) fn visible_limit(
    c: &Connection,
    session: SessionId,
    branch: Option<BranchId>,
    turn_id: TurnId,
) -> Result<Option<u64>> {
    let target = turn(c, session, turn_id)?;
    let Some(branch) = branch else {
        return Ok(None);
    };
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
    if target.branch_id == branch {
        if let TurnState::Pending { first_item } | TurnState::Withdrawn { first_item, .. } =
            target.state
        {
            let position = c
                .query_row(
                    "SELECT position FROM items WHERE id=?1 AND turn_id=?2 AND session_id=?3",
                    params![
                        first_item.to_string(),
                        turn_id.to_string(),
                        session.to_string()
                    ],
                    |r| natural(r, "position"),
                )
                .optional()
                .map_err(db)?
                .ok_or(AppError::NotFound)?;
            return Ok(Some(position));
        }
    }
    turn_reads::visible_limit(c, branch, turn_id)
}

pub(crate) fn items(
    c: &Connection,
    session: SessionId,
    branch: Option<BranchId>,
    turn_id: TurnId,
    position: crate::ItemPosition,
) -> Result<crate::ItemPage> {
    let last = visible_limit(c, session, branch, turn_id)?;
    let page = turn_reads::select_items(c, session, turn_id, position, last, &[], None)?;
    Ok(crate::ItemPage {
        range: page.range,
        items: turn_reads::materialize_items(page.items, |_| None)?,
    })
}

pub(crate) fn detail(
    c: &Connection,
    session: SessionId,
    branch: Option<BranchId>,
    item: ash_core::ItemId,
) -> Result<crate::ItemDetail> {
    let (turn_id, position): (TurnId, u64) = c
        .query_row(
            "SELECT turn_id,position FROM items WHERE id=?1 AND session_id=?2",
            params![item.to_string(), session.to_string()],
            |r| Ok((id(r, "turn_id")?, natural(r, "position")?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if visible_limit(c, session, branch, turn_id)?.is_some_and(|last| position > last) {
        return Err(AppError::NotFound.into());
    }
    let detail = turn_reads::detail(c, session, item)?;
    super::check_detail_size(&detail)?;
    Ok(detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ItemId, TurnKind, TurnResult, Usage};

    thread_local! {
        static VM_STEPS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
        static PRIVATE_SQL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    fn measure(
        c: &mut Connection,
        session: SessionId,
        branch: Option<BranchId>,
    ) -> (crate::DebugTurnPage, i64) {
        use rusqlite::{
            trace::{TraceEvent, TraceEventCodes},
            StatementStatus,
        };
        VM_STEPS.set(0);
        c.trace_v2(
            TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(|event| {
                if let TraceEvent::Profile(statement, _) = event {
                    VM_STEPS.set(
                        VM_STEPS.get() + i64::from(statement.get_status(StatementStatus::VmStep)),
                    );
                }
            }),
        );
        let page = history(c, session, branch, None).unwrap();
        c.trace_v2(TraceEventCodes::empty(), None);
        (page, VM_STEPS.get())
    }
    fn io_fixture() -> (Connection, SessionId, BranchId) {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE sessions(id TEXT PRIMARY KEY); CREATE TABLE branches(id TEXT PRIMARY KEY,session_id TEXT,head TEXT,fork TEXT,request TEXT NOT NULL DEFAULT '{}',provider_floor TEXT,next_queue INTEGER NOT NULL DEFAULT 0,rowid_ordered INTEGER NOT NULL DEFAULT 0); CREATE TABLE turns(id TEXT PRIMARY KEY,session_id TEXT,branch_id TEXT,created_at TEXT,state TEXT,state_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.kind')) VIRTUAL); CREATE INDEX turns_session ON turns(session_id,id); CREATE INDEX turns_session_order ON turns(session_id); CREATE INDEX turns_branch_state ON turns(session_id,branch_id,state_kind); CREATE TABLE items(id TEXT PRIMARY KEY,session_id TEXT,turn_id TEXT,position INTEGER,body TEXT,provider TEXT,kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL, UNIQUE(turn_id,position)); CREATE TABLE item_images(item_id TEXT,data BLOB); CREATE TABLE projects(id TEXT,directory TEXT); CREATE TABLE session_workspaces(session_id TEXT,project_id TEXT);").unwrap();
        let session = SessionId::new();
        c.execute("INSERT INTO sessions VALUES(?1)", [session.to_string()])
            .unwrap();
        let branch = BranchId::new();
        let project = ProjectId::new();
        c.execute(
            "INSERT INTO branches(id,session_id,head) VALUES(?1,?2,NULL)",
            params![branch.to_string(), session.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO projects VALUES(?1,'/workspace')",
            [project.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces VALUES(?1,?2)",
            params![session.to_string(), project.to_string()],
        )
        .unwrap();
        (c, session, branch)
    }
    fn pending(
        c: &Connection,
        session: SessionId,
        branch: BranchId,
        created: &str,
        with_item: bool,
    ) -> TurnId {
        let turn = TurnId::new();
        let item = ItemId::new();
        let state = serde_json::to_string(&TurnState::Pending { first_item: item }).unwrap();
        c.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            params![
                turn.to_string(),
                session.to_string(),
                branch.to_string(),
                created,
                state
            ],
        )
        .unwrap();
        if with_item {
            let body=serde_json::json!({"kind":"message","source":{"kind":"user"},"content":[{"kind":"text","text":"hello"}],"submission":null,"reply_to":null}).to_string();
            c.execute("INSERT INTO items(id,session_id,turn_id,position,body,provider) VALUES(?1,?2,?3,0,?4,?5)",params![item.to_string(),session.to_string(),turn.to_string(),body,"private provider"]).unwrap();
            c.execute(
                "INSERT INTO item_images VALUES(?1,zeroblob(4096))",
                [item.to_string()],
            )
            .unwrap();
        }
        turn
    }
    fn append_executions(
        c: &Connection,
        session: SessionId,
        branch: BranchId,
        count: usize,
        mut parent: Option<TurnCursor>,
    ) -> TurnId {
        let mut last = None;
        for _ in 0..count {
            let turn = pending(c, session, branch, "0", true);
            let state = TurnState::Finished {
                execution: TurnKind::Conversation,
                parent,
                started_at: "0".into(),
                finished_at: "1".into(),
                result: TurnResult::Yielded,
                usage: Usage::default(),
                consumed_through: None,
            };
            c.execute(
                "UPDATE turns SET state=?1 WHERE id=?2",
                params![serde_json::to_string(&state).unwrap(), turn.to_string()],
            )
            .unwrap();
            parent = Some(TurnCursor::EndOfTurn { turn_id: turn });
            last = Some(turn);
        }
        let turn = last.unwrap();
        let head = TurnHead::Fixed {
            cursor: TurnCursor::EndOfTurn { turn_id: turn },
        };
        c.execute(
            "UPDATE branches SET head=?1 WHERE id=?2",
            params![serde_json::to_string(&head).unwrap(), branch.to_string()],
        )
        .unwrap();
        turn
    }
    fn ordinary_page(
        c: &Connection,
        branch: BranchId,
        position: crate::HistoryPosition,
    ) -> crate::TurnHistoryPage {
        let session = c
            .query_row(
                "SELECT session_id FROM branches WHERE id=?1",
                [branch.to_string()],
                |row| id(row, "session_id"),
            )
            .unwrap();
        turn_reads::history(
            c,
            session,
            branch,
            position,
            crate::HistoryLimit::new(2).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn ordinary_history_matches_exact_pages_across_forks_and_rejects_off_path_edges() {
        use crate::HistoryPosition::{Before, Latest};
        let (c, session, root) = io_fixture();
        let oldest = append_executions(&c, session, root, 1, None);
        let fork_owner = append_executions(
            &c,
            session,
            root,
            3,
            Some(TurnCursor::EndOfTurn { turn_id: oldest }),
        );
        let item_id = c
            .query_row(
                "SELECT id FROM items WHERE turn_id=?1",
                [fork_owner.to_string()],
                |r| id(r, "id"),
            )
            .unwrap();
        let fork = TurnCursor::ThroughItem {
            turn_id: fork_owner,
            item_id,
        };
        let branch = BranchId::new();
        c.execute(
            "INSERT INTO branches(id,session_id,fork) VALUES(?1,?2,?3)",
            params![
                branch.to_string(),
                session.to_string(),
                serde_json::to_string(&fork).unwrap()
            ],
        )
        .unwrap();
        let child = append_executions(&c, session, branch, 1, Some(fork));
        // A migrated branch can prove each owned segment even when insertion
        // order does not order the segments relative to one another.
        c.execute("UPDATE turns SET rowid=-1 WHERE id=?1", [child.to_string()])
            .unwrap();
        let running = TurnState::Running {
            execution: TurnKind::Conversation,
            parent: Some(fork),
            started_at: "0".into(),
            usage: Usage::default(),
            consumed_through: None,
        };
        c.execute(
            "UPDATE turns SET state=?1 WHERE id=?2",
            params![serde_json::to_string(&running).unwrap(), child.to_string()],
        )
        .unwrap();
        c.execute(
            "UPDATE branches SET head=?1 WHERE id=?2",
            params![
                serde_json::to_string(&TurnHead::Running { turn_id: child }).unwrap(),
                branch.to_string()
            ],
        )
        .unwrap();
        let omitted = append_executions(
            &c,
            session,
            root,
            1,
            Some(TurnCursor::EndOfTurn {
                turn_id: fork_owner,
            }),
        );
        let queued = pending(&c, session, branch, "2", true);
        for owner in [root, branch] {
            super::super::branch_order::refresh_in(&c, owner).unwrap();
        }
        let positions = [
            Latest,
            Before { turn_id: child },
            Before {
                turn_id: fork_owner,
            },
            Before { turn_id: oldest },
        ];
        let pages = positions
            .iter()
            .map(|position| ordinary_page(&c, branch, position.clone()))
            .collect::<Vec<_>>();
        assert_eq!(pages[0].range.turn_ids, [fork_owner, child]);
        assert_eq!(pages[0].range.visible_ends[0], Some(fork));
        assert_eq!(
            pages[0].range.visible_ends[1],
            pages[0].range.visible_cursor
        );
        assert_eq!(pages[1].range.turn_ids.last(), Some(&fork_owner));
        assert!(pages[3].range.turn_ids.is_empty());
        for turn_id in [omitted, queued, TurnId::new()] {
            assert!(matches!(
                turn_reads::history(
                    &c,
                    session,
                    branch,
                    Before { turn_id },
                    crate::HistoryLimit::default()
                ),
                Err(ash_core::AshError::App(AppError::NotFound))
            ));
        }
        // The selected branch remains proven; an unproven ancestor must fall back.
        c.execute(
            "UPDATE branches SET rowid_ordered=0 WHERE id=?1",
            [root.to_string()],
        )
        .unwrap();
        for (page, position) in pages.into_iter().zip(positions) {
            assert_eq!(
                serde_json::to_value(page).unwrap(),
                serde_json::to_value(ordinary_page(&c, branch, position)).unwrap()
            );
        }
    }

    #[test]
    fn point_visibility_stops_at_target_without_validating_other_endpoints() {
        let (c, session, branch) = io_fixture();
        let older = append_executions(
            &c,
            session,
            branch,
            1,
            Some(TurnCursor::EndOfTurn {
                turn_id: TurnId::new(),
            }),
        );
        let head = append_executions(
            &c,
            session,
            branch,
            1,
            Some(TurnCursor::EndOfTurn { turn_id: older }),
        );
        let set_head = |cursor| {
            c.execute(
                "UPDATE branches SET head=?1 WHERE id=?2",
                params![
                    serde_json::to_string(&TurnHead::Fixed { cursor }).unwrap(),
                    branch.to_string(),
                ],
            )
            .unwrap();
        };
        set_head(TurnCursor::ThroughItem {
            turn_id: head,
            item_id: ItemId::new(),
        });
        assert_eq!(turn_reads::visible_limit(&c, branch, older).unwrap(), None);
        assert!(matches!(
            turn_reads::visible_limit(&c, branch, head),
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        // The exact Debug walk checks the head endpoint before reaching the missing parent.
        assert!(matches!(
            branch_turns(&c, session, branch, None),
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        set_head(TurnCursor::EndOfTurn { turn_id: head });
        assert!(matches!(
            branch_turns(&c, session, branch, None),
            Err(ash_core::AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            turn_reads::history(
                &c,
                session,
                branch,
                crate::HistoryPosition::Latest,
                crate::HistoryLimit::default(),
            ),
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
    }

    #[test]
    fn ordered_and_exact_debug_pages_agree_at_queue_boundaries() {
        let (c, session, branch) = io_fixture();
        let head = append_executions(&c, session, branch, crate::HISTORY_LIMIT + 1, None);
        let pending_id = pending(&c, session, branch, "2", true);
        let withdrawn = pending(&c, session, branch, "2", true);
        let TurnState::Pending { first_item } = turn(&c, session, withdrawn).unwrap().state else {
            unreachable!("fixture creates a pending turn");
        };
        c.execute(
            "UPDATE turns SET state=?1 WHERE id=?2",
            params![
                serde_json::to_string(&TurnState::Withdrawn {
                    first_item,
                    at: "3".into(),
                })
                .unwrap(),
                withdrawn.to_string(),
            ],
        )
        .unwrap();
        for (before, first) in [
            (None, withdrawn),
            (Some(withdrawn), pending_id),
            (Some(pending_id), head),
        ] {
            c.execute("UPDATE branches SET rowid_ordered=0", [])
                .unwrap();
            let exact = branch_turns(&c, session, branch, before).unwrap();
            branch_order::refresh_in(&c, branch).unwrap();
            let ordered = fast_branch_turns(&c, session, branch, before)
                .unwrap()
                .unwrap();
            assert_eq!(ordered, exact);
            assert_eq!(ordered.len(), crate::HISTORY_LIMIT + 1);
            assert_eq!(ordered[0].0.id, first);
        }
    }

    #[test]
    fn ordinary_latest_and_before_do_not_scan_deep_execution_segments() {
        use crate::HistoryPosition::{Before, Latest};
        use rusqlite::{
            trace::{TraceEvent, TraceEventCodes},
            StatementStatus,
        };
        let (mut c, session, branch) = io_fixture();
        let first_edge = append_executions(&c, session, branch, 8, None);
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        let measure = |c: &mut Connection, position| {
            VM_STEPS.set(0);
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_PROFILE,
                Some(|event| {
                    if let TraceEvent::Profile(statement, _) = event {
                        VM_STEPS.set(
                            VM_STEPS.get()
                                + i64::from(statement.get_status(StatementStatus::VmStep)),
                        );
                    }
                }),
            );
            let page = ordinary_page(c, branch, position);
            c.trace_v2(TraceEventCodes::empty(), None);
            assert_eq!(page.turns.len(), 2);
            VM_STEPS.get()
        };
        let baseline_latest = measure(&mut c, Latest);
        let baseline_before = measure(
            &mut c,
            Before {
                turn_id: first_edge,
            },
        );
        let head = append_executions(
            &c,
            session,
            branch,
            400,
            Some(TurnCursor::EndOfTurn {
                turn_id: first_edge,
            }),
        );
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        for (position, baseline) in [
            (Latest, baseline_latest),
            (
                Before {
                    turn_id: first_edge,
                },
                baseline_before,
            ),
            (Before { turn_id: head }, baseline_before),
        ] {
            let steps = measure(&mut c, position);
            assert!(
                steps <= 2 * baseline,
                "ordinary history VM work grew: {baseline} -> {steps}"
            );
        }
    }

    #[test]
    fn proven_deep_own_and_inherited_pages_have_bounded_vm_work() {
        let (mut c, session, branch) = io_fixture();
        let mut head = append_executions(&c, session, branch, 30, None);
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        let (_, baseline) = measure(&mut c, session, Some(branch));
        head = append_executions(
            &c,
            session,
            branch,
            400,
            Some(TurnCursor::EndOfTurn { turn_id: head }),
        );
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        let fork = BranchId::new();
        let cursor = TurnCursor::EndOfTurn { turn_id: head };
        c.execute(
            "INSERT INTO branches(id,session_id,head,fork) VALUES(?1,?2,?3,?4)",
            params![
                fork.to_string(),
                session.to_string(),
                serde_json::to_string(&TurnHead::Fixed { cursor }).unwrap(),
                serde_json::to_string(&cursor).unwrap()
            ],
        )
        .unwrap();
        super::super::branch_order::refresh_in(&c, fork).unwrap();
        for selected in [branch, fork] {
            let (page, after) = measure(&mut c, session, Some(selected));
            assert_eq!(page.turns.len(), crate::HISTORY_LIMIT);
            assert!(
                after <= baseline * 2,
                "deep branch VM work grew: {baseline} -> {after}"
            );
        }
    }
    #[test]
    fn incremental_order_proof_preserves_monotonic_chain_and_rejects_old_queue() {
        let (c, session, branch) = io_fixture();
        let first = append_executions(&c, session, branch, 1, None);
        super::super::branch_order::advance_in(&c, first).unwrap();
        let old = pending(&c, session, branch, "0", true);
        let second = append_executions(
            &c,
            session,
            branch,
            1,
            Some(TurnCursor::EndOfTurn { turn_id: first }),
        );
        super::super::branch_order::advance_in(&c, second).unwrap();
        let ordered = || {
            c.query_row(
                "SELECT rowid_ordered FROM branches WHERE id=?1",
                [branch.to_string()],
                |r| r.get::<_, bool>(0),
            )
            .unwrap()
        };
        assert!(ordered());
        let state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: Some(TurnCursor::EndOfTurn { turn_id: second }),
            started_at: "0".into(),
            finished_at: "1".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        };
        c.execute(
            "UPDATE turns SET state=?1 WHERE id=?2",
            params![serde_json::to_string(&state).unwrap(), old.to_string()],
        )
        .unwrap();
        c.execute(
            "UPDATE branches SET head=?1 WHERE id=?2",
            params![
                serde_json::to_string(&TurnHead::Fixed {
                    cursor: TurnCursor::EndOfTurn { turn_id: old }
                })
                .unwrap(),
                branch.to_string()
            ],
        )
        .unwrap();
        super::super::branch_order::advance_in(&c, old).unwrap();
        assert!(!ordered());
    }
    #[test]
    fn proven_fork_preserves_partial_endpoint_and_rejects_sibling_cursor() {
        let (c, session, branch) = io_fixture();
        let turn = append_executions(&c, session, branch, 1, None);
        let first: ItemId = c
            .query_row(
                "SELECT id FROM items WHERE turn_id=?1",
                [turn.to_string()],
                |r| id(r, "id"),
            )
            .unwrap();
        let second = ItemId::new();
        let body=serde_json::json!({"kind":"message","source":{"kind":"assistant"},"content":[],"submission":null,"reply_to":null}).to_string();
        c.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,1,?4)",
            params![
                second.to_string(),
                session.to_string(),
                turn.to_string(),
                body
            ],
        )
        .unwrap();
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        let fork = BranchId::new();
        let cursor = TurnCursor::ThroughItem {
            turn_id: turn,
            item_id: first,
        };
        c.execute(
            "INSERT INTO branches(id,session_id,fork,head) VALUES(?1,?2,?3,?4)",
            params![
                fork.to_string(),
                session.to_string(),
                serde_json::to_string(&cursor).unwrap(),
                serde_json::to_string(&TurnHead::Fixed { cursor }).unwrap()
            ],
        )
        .unwrap();
        super::super::branch_order::refresh_in(&c, fork).unwrap();
        let page = history(&c, session, Some(fork), None).unwrap();
        assert_eq!(page.turns.len(), 1);
        assert_eq!(page.turns[0].visible_end, Some(cursor));
        assert_eq!(page.turns[0].item_count, 1);
        assert!(detail(&c, session, Some(fork), second).is_err());
        let sibling = BranchId::new();
        let unrelated = pending(&c, session, sibling, "0", false);
        assert!(history(&c, session, Some(fork), Some(unrelated)).is_err());
    }
    #[test]
    fn detached_owned_suffix_invalidates_order_proof() {
        let (c, session, branch) = io_fixture();
        let first = append_executions(&c, session, branch, 1, None);
        let detached = pending(&c, session, branch, "0", true);
        let state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "0".into(),
            finished_at: "1".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        };
        c.execute(
            "UPDATE turns SET state=?1 WHERE id=?2",
            params![serde_json::to_string(&state).unwrap(), detached.to_string()],
        )
        .unwrap();
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        let ordered: bool = c
            .query_row(
                "SELECT rowid_ordered FROM branches WHERE id=?1",
                [branch.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!ordered);
        let page = history(&c, session, Some(branch), None).unwrap();
        assert_eq!(
            page.turns
                .iter()
                .map(|entry| entry.turn.id)
                .collect::<Vec<_>>(),
            vec![first]
        );
    }
    #[test]
    fn all_debug_pages_seek_insertion_order_without_scanning_older_history() {
        let (mut c, session, branch) = io_fixture();
        for _ in 0..30 {
            pending(&c, session, branch, "2099", true);
        }
        let (_, baseline) = measure(&mut c, session, None);
        let mut inserted = Vec::new();
        for _ in 0..400 {
            inserted.push(pending(&c, session, branch, "2000", true));
        }
        let (page, after) = measure(&mut c, session, None);
        assert_eq!(
            page.turns.iter().map(|v| v.turn.id).collect::<Vec<_>>(),
            inserted
                .iter()
                .rev()
                .take(crate::HISTORY_LIMIT)
                .copied()
                .collect::<Vec<_>>()
        );
        assert!(
            after <= baseline * 2,
            "history VM work grew: {baseline} -> {after}"
        );
        let next = history(&c, session, None, page.before).unwrap();
        assert_eq!(
            next.turns[0].turn.id,
            inserted[inserted.len() - crate::HISTORY_LIMIT - 1]
        );
    }
    #[tokio::test]
    async fn schema_twenty_eight_upgrades_debug_indexes_without_rewriting_history() {
        use ash_core::{ItemBody, MessageContent, MessageSource};
        let dir = tempfile::tempdir().unwrap();
        let c = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        c.execute_batch(concat!(
            include_str!("../../../ash-migrate/src/v27/storage/base.sql"),
            include_str!("../../../ash-migrate/src/v27/turn_storage.sql"),
            "\n",
            include_str!("../../../ash-migrate/src/v27/turn_branch_storage.sql"),
            include_str!("../../../ash-migrate/src/v27/storage/workspaces.sql"),
            include_str!("../../../ash-migrate/src/v27/creation_storage.sql"),
            include_str!("../../../ash-migrate/src/v27/bot_turn_storage.sql"),
            include_str!("../../../ash-migrate/src/v27/bot_thread_storage.sql"),
            "COMMIT;"
        ))
        .unwrap();
        let project = ProjectId::new();
        let session = SessionId::new();
        let branch = BranchId::new();
        let turn = TurnId::new();
        let item = ItemId::new();
        let usage = Usage {
            input_tokens: 17,
            output_tokens: 9,
            generation_ms: 12,
        };
        let state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "0".into(),
            finished_at: "1".into(),
            result: TurnResult::Yielded,
            usage,
            consumed_through: None,
        };
        let body = ItemBody::Message {
            source: MessageSource::User,
            content: vec![MessageContent::Text {
                text: "input".into(),
            }],
            submission: None,
            reply_to: None,
        };
        c.execute_batch("BEGIN").unwrap();
        c.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            params![project.to_string(), dir.path().to_str().unwrap()],
        )
        .unwrap();
        c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,'session',?4,'0','0')",params![session.to_string(),project.to_string(),branch.to_string(),r#"{"model":"fixture/model","profile":null,"system_prompt":null}"#]).unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'{}',1)",
            params![branch.to_string(), session.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces VALUES(?1,?2)",
            params![session.to_string(), project.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,'0',?4)",
            params![
                turn.to_string(),
                session.to_string(),
                branch.to_string(),
                serde_json::to_string(&state).unwrap()
            ],
        )
        .unwrap();
        c.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
            params![
                item.to_string(),
                session.to_string(),
                turn.to_string(),
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
        c.execute(
            "UPDATE branches SET head=?1 WHERE id=?2",
            params![
                serde_json::to_string(&TurnHead::Fixed {
                    cursor: TurnCursor::EndOfTurn { turn_id: turn }
                })
                .unwrap(),
                branch.to_string()
            ],
        )
        .unwrap();
        c.execute_batch(
            "DROP INDEX turns_session_order;
             DROP INDEX turns_branch_state;
             PRAGMA user_version=28;
             COMMIT;",
        )
        .unwrap();
        drop(c);
        let path = dir.path().join("ash.sqlite3");
        let before = std::fs::read(&path).unwrap();
        let error = super::super::Store::open(dir.path())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("unsupported database schema 28"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let backup = dir.path().join("offline-backup.sqlite");
        ash_migrate::apply(dir.path(), &backup).unwrap();
        let store = super::super::Store::open(dir.path()).await.unwrap();
        let page = store.debug_turns(session, None, None).await.unwrap();
        assert_eq!(page.turns.len(), 1);
        assert_eq!(page.turns[0].turn.id, turn);
        assert_eq!(page.turns[0].turn.state, state);
        assert_eq!(page.turns[0].input.as_ref().unwrap().id, item);
        store.close().await.unwrap();
        let c = Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        let version: i64 = c
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, ash_migrate::CURRENT_SCHEMA_VERSION);
        let indexes: i64 = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN ('turns_session_order','turns_branch_state')",[],|r|r.get(0)).unwrap();
        assert_eq!(indexes, 2);
        let column: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('branches') WHERE name='rowid_ordered')",[],|r|r.get(0)).unwrap();
        assert!(column);
        let ordered: bool = c
            .query_row(
                "SELECT rowid_ordered FROM branches WHERE id=?1",
                [branch.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!ordered, "upgrade must not rebuild an existing order proof");
        let updated_at: String = c
            .query_row(
                "SELECT updated_at FROM sessions WHERE id=?1",
                [session.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(updated_at, "0");
        let (stored_state, stored_body): (String, String) = c
            .query_row(
                "SELECT t.state,i.body FROM turns t JOIN items i ON i.turn_id=t.id WHERE t.id=?1",
                [turn.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<TurnState>(&stored_state).unwrap(),
            state
        );
        assert_eq!(
            serde_json::from_str::<ItemBody>(&stored_body).unwrap(),
            body
        );
    }
    #[test]
    fn branch_insertion_order_handles_an_older_queued_turn_with_a_newer_parent() {
        let (c, session, branch) = io_fixture();
        let old_queued = pending(&c, session, branch, "2099", true);
        let newer_parent = pending(&c, session, branch, "2000", true);
        let finished = |parent| TurnState::Finished {
            execution: TurnKind::Conversation,
            parent,
            started_at: "0".into(),
            finished_at: "1".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        };
        c.execute(
            "UPDATE turns SET state=?1 WHERE id=?2",
            params![
                serde_json::to_string(&finished(None)).unwrap(),
                newer_parent.to_string()
            ],
        )
        .unwrap();
        c.execute(
            "UPDATE turns SET state=?1 WHERE id=?2",
            params![
                serde_json::to_string(&finished(Some(TurnCursor::EndOfTurn {
                    turn_id: newer_parent
                })))
                .unwrap(),
                old_queued.to_string()
            ],
        )
        .unwrap();
        c.execute(
            "UPDATE branches SET head=?1 WHERE id=?2",
            params![
                serde_json::to_string(&TurnHead::Fixed {
                    cursor: TurnCursor::EndOfTurn {
                        turn_id: old_queued
                    }
                })
                .unwrap(),
                branch.to_string()
            ],
        )
        .unwrap();
        super::super::branch_order::refresh_in(&c, branch).unwrap();
        let ordered: bool = c
            .query_row(
                "SELECT rowid_ordered FROM branches WHERE id=?1",
                [branch.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!ordered);
        let page = history(&c, session, Some(branch), None).unwrap();
        assert_eq!(
            page.turns
                .iter()
                .map(|entry| entry.turn.id)
                .collect::<Vec<_>>(),
            vec![newer_parent, old_queued]
        );
    }
    #[test]
    fn debug_index_does_not_query_image_blobs_or_provider_columns() {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        let (c, session, branch) = io_fixture();
        let id = pending(&c, session, branch, "2000", true);
        c.execute("UPDATE item_images SET data=zeroblob(1000000)", [])
            .unwrap();
        PRIVATE_SQL.set(false);
        c.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(|event| {
                if let TraceEvent::Stmt(statement, _) = event {
                    let sql = statement.sql().to_ascii_lowercase();
                    if sql.contains("item_images") || sql.contains("provider") {
                        PRIVATE_SQL.set(true);
                    }
                }
            }),
        );
        let page = history(&c, session, None, None).unwrap();
        c.trace_v2(TraceEventCodes::empty(), None);
        assert!(!PRIVATE_SQL.get(), "debug index queried private storage");
        assert_eq!(page.turns[0].turn.id, id);
        let public = serde_json::to_string(&page).unwrap();
        assert!(!public.contains("private provider"));
    }
    #[test]
    fn branch_debug_page_work_is_independent_of_siblings_even_after_analyze() {
        let (mut c, session, branch) = io_fixture();
        let expected = pending(&c, session, branch, "2000", true);
        let (_, baseline) = measure(&mut c, session, Some(branch));
        for _ in 0..400 {
            pending(&c, session, BranchId::new(), "2099", false);
        }
        for analyzed in [false, true] {
            if analyzed {
                c.execute_batch("ANALYZE").unwrap();
            }
            let (page, after) = measure(&mut c, session, Some(branch));
            assert_eq!(
                page.turns.iter().map(|v| v.turn.id).collect::<Vec<_>>(),
                vec![expected]
            );
            assert!(
                after <= baseline * 2,
                "sibling VM work grew after analyze={analyzed}: {baseline} -> {after}"
            );
        }
    }
    #[test]
    fn debug_branch_paths_preserve_fork_endpoints_and_all_mode_keeps_detached_turns() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE sessions(id TEXT PRIMARY KEY); CREATE TABLE branches(id TEXT,session_id TEXT,head TEXT,fork TEXT,rowid_ordered INTEGER NOT NULL DEFAULT 0); CREATE TABLE turns(id TEXT PRIMARY KEY,session_id TEXT,branch_id TEXT,created_at TEXT,state TEXT,state_kind TEXT GENERATED ALWAYS AS (json_extract(state,'$.kind')) VIRTUAL); CREATE INDEX turns_session_order ON turns(session_id); CREATE INDEX turns_branch_state ON turns(session_id,branch_id,state_kind); CREATE TABLE items(id TEXT,session_id TEXT,turn_id TEXT,position INTEGER,body TEXT,kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL); CREATE TABLE projects(id TEXT,directory TEXT); CREATE TABLE session_workspaces(session_id TEXT,project_id TEXT);").unwrap();
        let session = SessionId::new();
        c.execute("INSERT INTO sessions VALUES(?1)", [session.to_string()])
            .unwrap();
        let other = SessionId::new();
        let parent_branch = BranchId::new();
        let fork = BranchId::new();
        let parent = TurnId::new();
        let queued = TurnId::new();
        let detached = TurnId::new();
        let first = ItemId::new();
        let later = ItemId::new();
        let pending = ItemId::new();
        let project = ProjectId::new();
        c.execute(
            "INSERT INTO projects VALUES(?1,'/workspace')",
            [project.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces VALUES(?1,?2)",
            params![session.to_string(), project.to_string()],
        )
        .unwrap();
        let cursor = TurnCursor::ThroughItem {
            turn_id: parent,
            item_id: first,
        };
        let head = serde_json::to_string(&TurnHead::Fixed { cursor }).unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,head) VALUES(?1,?2,?3)",
            params![fork.to_string(), session.to_string(), head],
        )
        .unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,head) VALUES(?1,?2,NULL)",
            params![parent_branch.to_string(), session.to_string()],
        )
        .unwrap();
        let finished = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "0".into(),
            finished_at: "1".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        };
        for (id, branch, state, created) in [
            (parent, parent_branch, finished.clone(), "1"),
            (detached, parent_branch, finished, "2"),
            (
                queued,
                fork,
                TurnState::Pending {
                    first_item: pending,
                },
                "3",
            ),
        ] {
            c.execute(
                "INSERT INTO turns VALUES(?1,?2,?3,?4,?5)",
                params![
                    id.to_string(),
                    session.to_string(),
                    branch.to_string(),
                    created,
                    serde_json::to_string(&state).unwrap()
                ],
            )
            .unwrap();
        }
        let body = serde_json::json!({"kind":"message","source":{"kind":"user"},"content":[{"kind":"text","text":"hello"}],"submission":null,"reply_to":null}).to_string();
        for (id, owner, pos) in [(first, parent, 0), (later, parent, 1), (pending, queued, 0)] {
            c.execute(
                "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
                params![
                    id.to_string(),
                    session.to_string(),
                    owner.to_string(),
                    pos,
                    body
                ],
            )
            .unwrap();
        }
        let all = history(&c, session, None, None).unwrap();
        assert_eq!(all.turns.len(), 3);
        assert!(all.turns.iter().any(|entry| entry.turn.id == detached));
        let page = history(&c, session, Some(fork), None).unwrap();
        assert_eq!(page.branch_id, Some(fork));
        assert_eq!(page.turns.len(), 2);
        let entry = page
            .turns
            .iter()
            .find(|entry| entry.turn.id == parent)
            .unwrap();
        assert_eq!(entry.visible_end, Some(cursor));
        assert_eq!(entry.item_count, 1);
        assert_eq!(
            visible_limit(&c, session, Some(fork), parent).unwrap(),
            Some(0)
        );
        assert!(detail(&c, session, Some(fork), later).is_err());
        assert!(detail(&c, session, None, later).is_ok());
        assert!(visible_limit(&c, other, Some(fork), parent).is_err());
        assert!(visible_limit(&c, session, Some(fork), detached).is_err());
        assert_eq!(
            visible_limit(&c, session, Some(fork), queued).unwrap(),
            Some(0)
        );
    }
}
