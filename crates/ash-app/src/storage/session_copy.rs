//! Independent copies of a session or the visible prefix of a completed reply.
use super::super::{encode, get_session, now, query, workspaces};
use super::{
    compaction, db, id, optional_id, params, position, provider, BranchId, BranchScope, Cut,
    ItemId, Result, TextBody, TextPreview, Transaction, Uuid,
};
use crate::{Origin, Session};
use ash_core::{AppError, AshError, SessionId};
use std::collections::HashMap;

struct Ids {
    destination: SessionId,
    branches: HashMap<BranchId, BranchId>,
    spans: HashMap<Uuid, Uuid>,
}

impl Ids {
    fn branch(&self, original: BranchId) -> Result<BranchId> {
        self.branches
            .get(&original)
            .copied()
            .ok_or(AppError::Conflict.into())
    }

    fn span(&self, original: Uuid) -> Result<Uuid> {
        self.spans
            .get(&original)
            .copied()
            .ok_or(AppError::Conflict.into())
    }

    fn item(&self, original: ItemId) -> ItemId {
        copy_id(self.destination, "item", Uuid::from(original)).into()
    }
}

fn copy_id(destination: SessionId, domain: &str, original: impl std::fmt::Display) -> Uuid {
    Uuid::new_v5(
        &destination.into(),
        format!("ash.flat-copy/{domain}/{original}").as_bytes(),
    )
}

struct BranchRow {
    id: BranchId,
    head: Option<Cut>,
    history: Option<i64>,
    next_position: i64,
    next_queue: i64,
    provider_floor: Option<i64>,
}

struct SpanRow {
    id: Uuid,
    owner: BranchId,
    first: i64,
    last: i64,
    parent: Option<Cut>,
}

fn branch_rows(tx: &Transaction<'_>, source: &str) -> Result<Vec<BranchRow>> {
    query(
        tx,
        "SELECT * FROM branches WHERE session_id=?1 ORDER BY id",
        [source],
        |r| {
            let head = optional_id(r, "head_span_id")?
                .zip(position(r, "head_position")?)
                .map(|(span, position)| Cut { span, position });
            Ok(BranchRow {
                id: id(r, "id")?,
                head,
                history: r.get("history_head")?,
                next_position: r.get("next_position")?,
                next_queue: r.get("next_queue")?,
                provider_floor: r.get("provider_floor")?,
            })
        },
    )
}

fn span_rows(tx: &Transaction<'_>, source: &str) -> Result<Vec<SpanRow>> {
    // A parent's first position is <= its cut and the cut is < the child's
    // first position, so this ordering satisfies the real span-insert trigger.
    query(
        tx,
        "SELECT * FROM history_spans WHERE session_id=?1 ORDER BY first_position,id",
        [source],
        |r| {
            let parent = optional_id(r, "parent_span_id")?
                .zip(position(r, "parent_position")?)
                .map(|(span, position)| Cut { span, position });
            Ok(SpanRow {
                id: id(r, "id")?,
                owner: id(r, "owner_branch_id")?,
                first: r.get("first_position")?,
                last: r.get("last_position")?,
                parent,
            })
        },
    )
}

fn mapped_cut(ids: &Ids, cut: Option<Cut>) -> Result<(Option<String>, Option<i64>)> {
    match cut {
        Some(cut) => Ok((
            Some(ids.span(cut.span)?.to_string()),
            Some(super::integer(cut.position.get())?),
        )),
        None => Ok((None, None)),
    }
}

struct ItemRow {
    branch: BranchId,
    at: Option<i64>,
    kind: String,
    visibility: String,
    body: String,
    preview: Option<String>,
    tool_attachments: String,
    withdrawn_at: Option<String>,
}

fn remap_item(ids: &Ids, item: &mut ItemRow) -> Result<()> {
    if item.at.is_none() && (item.kind != "message" || item.visibility != "public") {
        // Recovery retains an abandoned tool reservation as a private
        // identity, not as a tool result or a position in history.
        return if item.kind == "tool"
            && item.visibility == "private"
            && item.body == "null"
            && item.preview.is_none()
        {
            Ok(())
        } else {
            Err(AppError::Conflict.into())
        };
    }
    match item.kind.as_str() {
        "provider_response" | "provider_erased"
            if item.at.is_some() && item.visibility == "private" && item.preview.is_none() =>
        {
            // Keep the exact response proof and its cut, but never copy opaque state.
            let mut boundary: provider::Boundary = serde_json::from_str(&item.body).map_err(db)?;
            boundary.execution = copy_id(ids.destination, "execution", boundary.execution);
            item.kind = "provider_erased".into();
            item.body = encode(&boundary)?;
        }
        "message" => {
            let mut body: TextBody = serde_json::from_str(&item.body).map_err(db)?;
            let Some(preview) = item.preview.as_mut() else {
                return Err(AppError::Conflict.into());
            };
            let mut projected: TextPreview = serde_json::from_str(preview).map_err(db)?;
            match (&mut body, &mut projected) {
                (
                    TextBody::Plugin {
                        attempt,
                        submission,
                        ..
                    },
                    TextPreview::Plugin {
                        attempt: other,
                        submission: view,
                        ..
                    },
                ) if attempt == other && *submission == *view => {
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (
                    TextBody::User { submission, .. },
                    TextPreview::User {
                        submission: view, ..
                    },
                ) if *submission == *view => {
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (
                    TextBody::ScheduledTask {
                        submission,
                        schedule_id,
                        scheduled_at,
                        ..
                    },
                    TextPreview::ScheduledTask {
                        submission: view,
                        schedule_id: projected_id,
                        scheduled_at: projected_at,
                        ..
                    },
                ) if *submission == *view
                    && schedule_id == projected_id
                    && scheduled_at == projected_at =>
                {
                    // Schedules are external provenance, not copied Bot configuration.
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (
                    TextBody::Agent {
                        origin, submission, ..
                    },
                    TextPreview::Agent {
                        origin: projected_origin,
                        submission: view,
                        ..
                    },
                ) if origin == projected_origin && *submission == *view => {
                    // The first child delivery refers to the original parent,
                    // which is not part of an independent whole-session copy.
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (
                    TextBody::Script {
                        parent_tool_id,
                        submission,
                        ..
                    },
                    TextPreview::Script {
                        parent_tool_id: view_id,
                        submission: view,
                        ..
                    },
                ) if parent_tool_id == view_id && *submission == *view => {
                    *parent_tool_id = ids.item(*parent_tool_id);
                    *view_id = *parent_tool_id;
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (
                    TextBody::CommandFinished {
                        command_id,
                        submission,
                        ..
                    },
                    TextPreview::CommandFinished {
                        command_id: view_id,
                        submission: view,
                        ..
                    },
                ) if command_id == view_id && *submission == *view => {
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (
                    TextBody::AgentFinished {
                        report, submission, ..
                    },
                    TextPreview::AgentFinished {
                        report: projected_report,
                        submission: view,
                        ..
                    },
                ) if report == projected_report && *submission == *view => {
                    // The source child and its execution remain outside this copy.
                    submission.original_branch_id = ids.branch(submission.original_branch_id)?;
                    *view = submission.clone();
                    item.body = encode(&body)?;
                    *preview = encode(&projected)?;
                }
                (TextBody::Assistant { .. }, TextPreview::Assistant { .. })
                    if item.at.is_some() => {}
                _ => return Err(AppError::Conflict.into()),
            }
        }
        "summary" => {
            let mut body: compaction::Body = serde_json::from_str(&item.body).map_err(db)?;
            if let compaction::Body::Finished { covered, .. }
            | compaction::Body::LiveFinished { covered, .. } = &mut body
            {
                covered.span = ids.span(covered.span)?;
                item.body = encode(&body)?;
            }
        }
        "context" => {
            let mut body: super::context::Body = serde_json::from_str(&item.body).map_err(db)?;
            body.execution = copy_id(ids.destination, "execution", body.execution);
            item.body = encode(&body)?;
        }
        "tool" => {
            let mut body: super::tool::Body = serde_json::from_str(&item.body).map_err(db)?;
            let Some(preview) = item.preview.as_mut() else {
                return Err(AppError::Conflict.into());
            };
            let mut view: super::tool::Preview = serde_json::from_str(preview).map_err(db)?;
            if body.call_id != view.call_id
                || body.name != view.name
                || body.member.parent_tool_id != view.parent_tool_id
            {
                return Err(AppError::Conflict.into());
            }
            let mapped = ash_core::ToolCallId::from_provider(
                copy_id(ids.destination, "call", body.call_id.as_str()).to_string(),
            );
            body.member.parent_tool_id = body.member.parent_tool_id.map(|id| ids.item(id));
            view.parent_tool_id = body.member.parent_tool_id;
            body.call_id = mapped.clone();
            view.call_id = mapped;
            *preview = encode(&view)?;
            item.body = encode(&body)?;
        }
        "reasoning" | "error" => {}
        // Do not copy a new codec with unrecognized internal references.
        _ => return Err(AppError::Conflict.into()),
    }
    Ok(())
}

fn copy_items(
    tx: &Transaction<'_>,
    ids: &Ids,
    source: &str,
    destination: &str,
    range: Option<&SpanRow>,
) -> Result<()> {
    // Source and destination have disjoint session and branch IDs. Stream
    // source rows, keeping just one decoded body alive while writing the copy.
    let mut read = tx.prepare_cached(if range.is_some() {
        "SELECT * FROM items WHERE session_id=?1 AND branch_id=?2 AND position BETWEEN ?3 AND ?4"
    } else {
        "SELECT * FROM items WHERE session_id=?1 ORDER BY id"
    }).map_err(db)?;
    let mut rows = match range {
        Some(s) => read.query(params![source, s.owner.to_string(), s.first, s.last]),
        None => read.query([source]),
    }
    .map_err(db)?;
    while let Some(row) = rows.next().map_err(db)? {
        let original = id(row, "id").map_err(db)?;
        let mut item = ItemRow {
            branch: id(row, "branch_id").map_err(db)?,
            at: row.get("position").map_err(db)?,
            kind: row.get("kind").map_err(db)?,
            visibility: row.get("visibility").map_err(db)?,
            body: row.get("body").map_err(db)?,
            preview: row.get("preview").map_err(db)?,
            tool_attachments: row.get("tool_attachments").map_err(db)?,
            withdrawn_at: row.get("withdrawn_at").map_err(db)?,
        };
        remap_item(ids, &mut item)?;
        let item_id = ids.item(original).to_string();
        tx.execute(
            "INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview,tool_attachments,withdrawn_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                item_id,
                destination,
                ids.branch(item.branch)?.to_string(),
                item.kind,
                item.visibility,
                item.body,
                item.preview,
                item.tool_attachments,
                item.withdrawn_at
            ],
        )
        .map_err(db)?;
        // Message attachments must be inserted before the copied Item is positioned.
        tx.execute(
            "INSERT INTO item_images(item_id,content_index,data)
            SELECT ?2,content_index,data FROM item_images WHERE item_id=?1",
            params![original.to_string(), item_id],
        )
        .map_err(db)?;
        if let Some(at) = item.at {
            tx.execute(
                "UPDATE items SET position=?2,tool_receipt=?3 WHERE id=?1",
                params![
                    item_id,
                    at,
                    row.get::<_, Option<String>>("tool_receipt").map_err(db)?
                ],
            )
            .map_err(db)?;
        }
    }
    Ok(())
}

fn copy_marks_and_queue(
    tx: &Transaction<'_>,
    ids: &Ids,
    source: &str,
    destination: &str,
) -> Result<()> {
    let mut marks = tx.prepare("SELECT m.* FROM branch_marks m JOIN branches b ON b.id=m.branch_id WHERE b.session_id=?1").map_err(db)?;
    copy_marks(tx, ids, marks.query([source]).map_err(db)?)?;
    copy_queue(tx, ids, source, destination)
}

fn copy_marks(tx: &Transaction<'_>, ids: &Ids, mut rows: rusqlite::Rows<'_>) -> Result<()> {
    while let Some(row) = rows.next().map_err(db)? {
        let owner = ids.branch(id(row, "branch_id").map_err(db)?)?;
        let execution = copy_id(
            ids.destination,
            "execution",
            id::<Uuid>(row, "execution_id").map_err(db)?,
        );
        tx.execute(
            "INSERT INTO branch_marks(branch_id,position,kind,execution_id,result,elapsed_ms)
            VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                owner.to_string(),
                row.get::<_, i64>("position").map_err(db)?,
                row.get::<_, String>("kind").map_err(db)?,
                execution.to_string(),
                row.get::<_, Option<String>>("result").map_err(db)?,
                row.get::<_, Option<i64>>("elapsed_ms").map_err(db)?
            ],
        )
        .map_err(db)?;
    }
    Ok(())
}
fn copy_queue(tx: &Transaction<'_>, ids: &Ids, source: &str, destination: &str) -> Result<()> {
    let mut queue = tx.prepare("SELECT branch_id,queue_order,item_id,mode FROM queue WHERE session_id=?1 ORDER BY branch_id,queue_order").map_err(db)?;
    let mut rows = queue.query([source]).map_err(db)?;
    while let Some(row) = rows.next().map_err(db)? {
        let owner = ids.branch(id(row, "branch_id").map_err(db)?)?;
        let item = ids.item(id(row, "item_id").map_err(db)?);
        tx.execute(
            "INSERT INTO queue(session_id,branch_id,queue_order,item_id,mode)
            VALUES (?1,?2,?3,?4,?5)",
            params![
                destination,
                owner.to_string(),
                row.get::<_, i64>("queue_order").map_err(db)?,
                item.to_string(),
                row.get::<_, String>("mode").map_err(db)?
            ],
        )
        .map_err(db)?;
    }
    Ok(())
}

// Either session may have moved to a new branch since the original request.
fn matches_copy(
    tx: &Transaction<'_>,
    source: SessionId,
    destination: SessionId,
    fork: Option<BranchId>,
) -> Result<bool> {
    let mut exists = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM branches WHERE session_id=?1 AND id=?2)")
        .map_err(db)?;
    let mut contains = |branch: BranchId| {
        exists
            .query_row(params![destination.to_string(), branch.to_string()], |r| {
                r.get::<_, bool>(0)
            })
            .map_err(db)
    };
    if let Some(branch) = fork {
        return contains(branch);
    }
    let mut stmt = tx
        .prepare_cached("SELECT id FROM branches WHERE session_id=?1")
        .map_err(db)?;
    let mut rows = stmt.query([source.to_string()]).map_err(db)?;
    while let Some(row) = rows.next().map_err(db)? {
        let branch = id::<BranchId>(row, "id").map_err(db)?;
        if contains(copy_id(destination, "branch", branch).into())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reply_rows(
    tx: &Transaction<'_>,
    original: &Session,
    item: ItemId,
) -> Result<(Vec<BranchRow>, Vec<SpanRow>)> {
    let scope = super::super::session_access::scope(original);
    let prefix = super::fork::reply(tx, scope, item)?;
    let mut at = prefix.head;
    let mut spans = Vec::new();
    while let Some(cut) = at {
        let segment = super::span(tx, scope, cut)?;
        spans.push(SpanRow {
            id: cut.span,
            owner: segment.owner,
            first: super::integer(segment.first.get())?,
            last: super::integer(cut.position.get())?,
            parent: segment.parent,
        });
        at = segment.parent;
    }
    spans.reverse();
    let end = prefix.head.ok_or(AppError::Conflict)?;
    Ok((
        vec![BranchRow {
            id: scope.branch_id,
            head: Some(end),
            history: prefix
                .history
                .map(|p| super::integer(p.get()))
                .transpose()?,
            next_position: super::successor(end.position)?,
            next_queue: 1,
            provider_floor: Some(super::integer(end.position.get())?),
        }],
        spans,
    ))
}

fn write_history(
    tx: &Transaction<'_>,
    ids: &Ids,
    source: &str,
    branches: &[BranchRow],
    spans: &[SpanRow],
    partial: bool,
) -> Result<()> {
    let destination_key = ids.destination.to_string();
    for b in branches {
        tx.execute(
            "INSERT INTO branches(id,session_id,next_position,next_queue,provider_floor) VALUES (?1,?2,?3,?4,?5)",
            params![
                ids.branch(b.id)?.to_string(),
                destination_key,
                b.next_position,
                b.next_queue,
                b.provider_floor
            ],
        )
        .map_err(db)?;
    }
    if partial {
        let mut marks = tx
            .prepare_cached(
                "SELECT * FROM branch_marks WHERE branch_id=?1 AND position BETWEEN ?2 AND ?3",
            )
            .map_err(db)?;
        for range in spans {
            copy_items(tx, ids, source, &destination_key, Some(range))?;
            copy_marks(
                tx,
                ids,
                marks
                    .query(params![range.owner.to_string(), range.first, range.last])
                    .map_err(db)?,
            )?;
        }
    } else {
        copy_items(tx, ids, source, &destination_key, None)?;
        copy_marks_and_queue(tx, ids, source, &destination_key)?;
    }
    for s in spans {
        let (parent, parent_position) = mapped_cut(ids, s.parent)?;
        tx.execute("INSERT INTO history_spans(id,session_id,owner_branch_id,first_position,last_position,parent_span_id,parent_position)
            VALUES (?1,?2,?3,?4,?5,?6,?7)", params![ids.span(s.id)?.to_string(), destination_key, ids.branch(s.owner)?.to_string(), s.first, s.last, parent, parent_position]).map_err(db)?;
    }
    for b in branches {
        let (span, at) = mapped_cut(ids, b.head)?;
        tx.execute(
            "UPDATE branches SET head_span_id=?2,head_position=?3,history_head=?4 WHERE id=?1",
            params![ids.branch(b.id)?.to_string(), span, at, b.history],
        )
        .map_err(db)?;
    }
    Ok(())
}

/// The writer owns the transaction and stages the new owner/catalog before
/// commit. `None` is an exact destination replay, not another copy or grant.
pub(in crate::storage) fn copy_in(
    tx: &Transaction<'_>,
    original: &Session,
    destination: SessionId,
    anchor: Option<ItemId>,
    before_new: impl FnOnce() -> Result<()>,
) -> Result<Option<BranchScope>> {
    let source = original.id;
    if source == destination {
        return Err(AppError::Conflict.into());
    }
    let origin = Some(Origin { session_id: source });
    let fork_id = anchor.map(|item| BranchId::from(copy_id(destination, "fork", item)));
    match get_session(tx, destination) {
        Ok(found) => {
            return if found.origin == origin
                && found.project_id == original.project_id
                && found.parent_id.is_none()
                && found.root_id == destination
                && matches_copy(tx, source, destination, fork_id)?
            {
                Ok(None)
            } else {
                Err(AppError::Conflict.into())
            };
        }
        Err(AshError::App(AppError::NotFound)) => {}
        Err(error) => return Err(error),
    }
    before_new()?;
    let source_key = source.to_string();
    let destination_key = destination.to_string();
    let active = tx
        .query_row(
            "SELECT execution_id IS NOT NULL FROM sessions WHERE id=?1",
            [&source_key],
            |r| r.get::<_, bool>(0),
        )
        .map_err(db)?;
    if active {
        return Err(AppError::Busy.into());
    }
    let (branches, spans) = match anchor {
        Some(item) => reply_rows(tx, original, item)?,
        None => (branch_rows(tx, &source_key)?, span_rows(tx, &source_key)?),
    };

    let ids = Ids {
        destination,
        branches: if let Some(target) = fork_id {
            spans
                .iter()
                .map(|s| (s.owner, target))
                .chain([(original.selected_branch_id, target)])
                .collect()
        } else {
            branches
                .iter()
                .map(|b| {
                    (
                        b.id,
                        copy_id(destination, "branch", Uuid::from(b.id)).into(),
                    )
                })
                .collect()
        },
        spans: spans
            .iter()
            .map(|s| (s.id, copy_id(destination, "span", s.id)))
            .collect(),
    };
    let selected = ids.branch(original.selected_branch_id)?;
    tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,title,config,origin,
        created_at,updated_at,usage,dispatch_state,last_result)
        SELECT ?2,project_id,?2,?3,name,?7,config,?4,?5,?5,coalesce(?6,usage),'paused',CASE WHEN ?6 IS NULL THEN last_result END FROM sessions WHERE id=?1",
        params![source_key, destination_key, selected.to_string(), encode(&origin)?, now(),anchor.map(|_|encode(&ash_core::Usage::default())).transpose()?, original.title]).map_err(db)?;
    workspaces::bind_in(tx, destination, workspaces::project_in(tx, source)?)?;
    workspaces::inherit(tx, source, destination)?;
    tx.execute(
        "INSERT INTO session_child_models(session_id,model)
         SELECT ?2,model FROM session_child_models WHERE session_id=?1",
        params![source_key, destination_key],
    )
    .map_err(db)?;
    write_history(tx, &ids, &source_key, &branches, &spans, anchor.is_some())?;
    Ok(Some(BranchScope {
        session_id: destination,
        branch_id: selected,
    }))
}

#[cfg(test)]
#[path = "session_copy_tests.rs"]
mod tests;
