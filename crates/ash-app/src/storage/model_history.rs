//! Project the bounded, lossless model request from the private selected cut.
//! Neither the public history head, the preview, nor the active consumption
//! counter can substitute for the saved path and per-input acceptance marks.
use super::{
    db, id, integer, load_input, load_slots, position, reasoning_body, span, AgentReference,
    BranchId, BranchScope, Connection, Cut, ExecutionId, InputSlot, InputSource, Position, Result,
    Span, TextBody,
};
use crate::session_publication::MAX_TOOL_BATCH;
use ash_core::ToolCallId;
use ash_core::{AppError, Content, Input, ItemId, ModelContext, ModelItem, MAX_INPUT_BYTES};
use rusqlite::{params, OptionalExtension};
use std::{collections::HashSet, sync::Arc};
use uuid::Uuid;

#[cfg(test)]
#[path = "live_compaction_replay_tests.rs"]
mod live_compaction_tests;

pub(super) const MAX_PREFIX_BYTES: usize = 128 * 1024;
// Large inputs have a separate replay allowance. Small inputs still share
// the ordinary prefix budget with baseline, tool and output records.
const MAX_SHARED_INPUT_BYTES: usize = 64 * 1024;
const MAX_REPLAY_INPUT_BYTES: usize = 2 * MAX_INPUT_BYTES;
// Allow one full input's sixfold JSON expansion plus a bounded envelope.
// The provider may require compaction before sending a larger replay prefix.
pub(crate) const MAX_PROVIDER_REQUEST_BYTES: usize = 7 * MAX_INPUT_BYTES;
// Include up to one execution's output in addition to the bounded replay inputs.
pub(crate) const MAX_EXECUTION_CONTEXT_BYTES: usize = 3 * MAX_INPUT_BYTES;
const MAX_ROWS: usize = 2048;

pub(super) fn content_payload(content: &Content) -> usize {
    match content {
        Content::Text(text) => text.len(),
        Content::Image { media_type, data } => media_type.len() + data.len(),
    }
}

pub(super) fn input_payload(input: &Input) -> usize {
    input.content.iter().map(content_payload).sum()
}

pub(super) fn text_body(row: &rusqlite::Row<'_>, column: usize, limit: usize) -> Result<TextBody> {
    // Limit allocation before decoding. JSON may escape every byte using six bytes.
    let body = row
        .get_ref(column)
        .and_then(|v| Ok(v.as_str()?))
        .map_err(db)?;
    if body.len() > 6 * limit + 16 * 1024 {
        return Err(AppError::PayloadTooLarge.into());
    }
    serde_json::from_str(body).map_err(|_| AppError::Forbidden.into())
}

pub(super) fn project(
    c: &Connection,
    scope: BranchScope,
    head: Option<Cut>,
    input: &Input,
) -> Result<ModelContext> {
    project_bytes(c, scope, head, input_payload(input))
}

impl super::Branch {
    pub(super) fn validate_input_prefix(
        &self,
        c: &Connection,
        target: BranchScope,
        source: InputSource,
        payload: usize,
    ) -> Result<()> {
        if self.execution.is_none() {
            let bytes = payload + sender_label(source).as_ref().map_or(0, content_payload);
            project_bytes(c, target, self.head, bytes)?;
        }
        Ok(())
    }
}

fn project_bytes(
    c: &Connection,
    scope: BranchScope,
    head: Option<Cut>,
    bytes: usize,
) -> Result<ModelContext> {
    let mut projected = scan(c, scope, head)?;
    if projected
        .exchange
        .as_ref()
        .is_some_and(|exchange| exchange.batch.is_some())
    {
        return Err(AppError::Forbidden.into());
    }
    projected.finish(None)?;
    projected.add_input_bytes(bytes)?;
    Ok(projected.context)
}

pub(super) fn validate_context_replay(
    c: &Connection,
    scope: BranchScope,
    head: Cut,
    execution: ExecutionId,
    consumed: Position,
) -> Result<()> {
    let replayed = scan(c, scope, Some(head))?;
    if !replayed.exchange.is_some_and(|exchange| {
        exchange.owner == scope.branch_id
            && exchange.execution == execution.0
            && exchange.consumed == consumed
    }) {
        return Err(AppError::Conflict.into());
    }
    Ok(())
}

pub(super) fn compact_prefix(
    c: &Connection,
    scope: BranchScope,
    covered: Cut,
    through: Position,
) -> Result<(Uuid, ModelContext)> {
    let mut projected = replay(c, scope, Some(covered))?;
    let closed = projected
        .compaction_boundary()
        .filter(|boundary| boundary.owner == scope.branch_id && boundary.cut == covered)
        .filter(|_| projected.public_head == Some(through))
        .ok_or(AppError::Forbidden)?;
    projected.context.invalidate_continuations();
    Ok((closed.execution, projected.context))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Inbox,
    Response,
    Other,
}

#[derive(Clone, Copy)]
struct Closed {
    owner: BranchId,
    cut: Cut,
    execution: Uuid,
}

fn replay(c: &Connection, scope: BranchScope, head: Option<Cut>) -> Result<Projection> {
    let mut projection = scan(c, scope, head)?;
    // A fixed selected cut may end inside a response, before its private end.
    projection.finish(None)?;
    Ok(projection)
}

pub(super) fn require_live_compaction_cut(
    c: &Connection,
    scope: BranchScope,
    execution: ExecutionId,
    covered: Cut,
    through: Position,
) -> Result<()> {
    let selected = super::active_branch(c, scope, execution)?;
    if selected.head != Some(covered) || selected.history_head != Some(through) {
        return Err(AppError::Conflict.into());
    }
    let projection = scan(c, scope, Some(covered))?;
    if projection.tool_boundary != Some((covered, scope.branch_id))
        || projection.public_head != Some(through)
        || !projection.is_live_tool_boundary(scope.branch_id)
        || !projection
            .exchange
            .as_ref()
            .is_some_and(|e| e.execution == execution.0)
    {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}

fn scan(c: &Connection, scope: BranchScope, head: Option<Cut>) -> Result<Projection> {
    let session = scope.session_id.to_string();
    let floor: Option<i64> = c
        .query_row(
            "SELECT provider_floor FROM branches WHERE session_id=?1 AND id=?2",
            params![session, scope.branch_id.to_string()],
            |r| r.get(0),
        )
        .map_err(db)?;
    let mut ranges = Vec::new();
    let mut unknown_effect = false;
    let mut range_count = 0;
    let mut too_many_ranges = false;
    let mut at = head;
    let mut checkpoint = None;
    while let Some(cut) = at {
        let current_span = span(c, scope, cut)?;
        unknown_effect |= c.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE session_id=?1 AND branch_id=?2 AND position IS NULL AND kind='tool' AND visibility='private')",
            params![session, current_span.owner.to_string()],
            |row| row.get::<_, bool>(0),
        ).map_err(db)?;
        if let Some(found) = checkpoint_in_span(c, scope, &current_span, cut)? {
            if too_many_ranges {
                return Err(AppError::PayloadTooLarge.into());
            }
            if let Some(next) = found
                .close
                .position
                .get()
                .checked_add(1)
                .and_then(Position::new)
            {
                if next <= cut.position {
                    ranges.push((current_span.owner, next, cut));
                }
            }
            checkpoint = Some(found);
            break;
        }
        range_count += 1;
        if range_count <= MAX_ROWS {
            ranges.push((current_span.owner, current_span.first, cut));
        } else {
            too_many_ranges = true;
        }
        at = current_span.parent;
    }
    if checkpoint.is_none() && too_many_ranges {
        return Err(AppError::PayloadTooLarge.into());
    }
    let mut projection = Projection::from_checkpoint(checkpoint, unknown_effect)?;
    let mut compact_mark = None;
    let mut confirmed_edge = None;
    let mut count = 0;
    let mut route = None;
    let mut query = c
        .prepare(
            "SELECT position,kind,visibility,body,provider,NULL AS execution_id,NULL AS result,id,tool_attachments,response_budget
        FROM items WHERE session_id=?1 AND branch_id=?2 AND position BETWEEN ?3 AND ?4
        UNION ALL SELECT position,kind,'mark',NULL,NULL,execution_id,result,NULL,NULL,NULL FROM branch_marks
        WHERE branch_id=?2 AND position BETWEEN ?3 AND ?4 ORDER BY position",
        )
        .map_err(db)?;
    for (owner, first, cut) in ranges.into_iter().rev() {
        let last = cut.position;
        let mut rows = query
            .query(params![
                session,
                owner.to_string(),
                integer(first.get())?,
                integer(last.get())?
            ])
            .map_err(db)?;
        let mut previous = None;
        while let Some(row) = rows.next().map_err(db)? {
            count += 1;
            if count > MAX_ROWS {
                return Err(AppError::PayloadTooLarge.into());
            }
            let at = position(row, "position")
                .map_err(db)?
                .ok_or(AppError::Conflict)?;
            if previous.map_or(at != first, |prev| at <= prev) {
                return Err(AppError::Conflict.into());
            }
            previous = Some(at);
            let kind = row
                .get_ref("kind")
                .and_then(|v| Ok(v.as_str()?))
                .map_err(db)?;
            let visibility = row
                .get_ref("visibility")
                .and_then(|v| Ok(v.as_str()?))
                .map_err(db)?;
            if row.get_ref(4).map_err(db)?.data_type() != rusqlite::types::Type::Null
                && (visibility, kind) != ("private", "provider_response")
            {
                return Err(AppError::Forbidden.into());
            }
            if compact_mark.is_some() && (visibility, kind) != ("mark", "closed") {
                return Err(AppError::Forbidden.into());
            }
            if !projection.pending_context.is_empty()
                && !matches!(
                    (visibility, kind),
                    ("mark", "input_accepted" | "closed")
                        | ("public", "error" | "context")
                        | ("private", "context")
                )
            {
                return Err(AppError::Forbidden.into());
            }
            if !projection.supplemental.is_empty()
                && !matches!(
                    (visibility, kind),
                    ("public", "message") | ("mark", "inputs_received")
                )
            {
                return Err(AppError::Forbidden.into());
            }
            let prior_close = projection.compaction_boundary();
            projection.closed = None;
            let row_cut = Cut {
                position: at,
                ..cut
            };
            let prior_tool = projection.tool_boundary.take();
            let prior_edge = confirmed_edge.take();
            let mut edge = None;
            match (visibility, kind) {
                ("private", "provider_response" | "provider_erased") => {
                    let erased = kind == "provider_erased";
                    if !erased && owner == scope.branch_id && route.is_none() {
                        route = Some(
                            c.query_row(
                                "SELECT json_extract(config,'$.model') FROM sessions
                            WHERE id=?1 AND selected_branch_id=?2",
                                params![session, scope.branch_id.to_string()],
                                |row| row.get::<_, Option<String>>(0),
                            )
                            .map_err(db)?,
                        );
                    }
                    let route = if owner == scope.branch_id {
                        route.as_ref().and_then(|route| route.as_deref())
                    } else {
                        None
                    };
                    let ignore_provider = owner == scope.branch_id
                        && floor.is_some_and(|floor| {
                            i64::try_from(at.get()).is_ok_and(|position| position <= floor)
                        });
                    let (tools, ended) =
                        projection.provider_response(row, owner, route, erased, ignore_provider)?;
                    if tools {
                        projection.tool_boundary = Some((row_cut, owner));
                    }
                    edge = Some(if ended { Edge::Response } else { Edge::Other });
                }
                ("public", "error") => {
                    projection.pending = None;
                    projection.compactable = false;
                }
                ("public", "message") => {
                    let body = text_body(
                        row,
                        3,
                        MAX_INPUT_BYTES
                            .min(MAX_REPLAY_INPUT_BYTES - projection.input_bytes)
                            .max(MAX_PREFIX_BYTES),
                    )?;
                    projection.message(owner, at, id(row, "id").map_err(db)?, body)?;
                }
                ("public", "reasoning") => {
                    let body = reasoning_body(row, 3)?;
                    if body.incomplete {
                        projection.mark_incomplete(owner);
                    } else if !body.text.is_empty() {
                        projection.add_bytes(body.text.len())?;
                        let exchange = projection
                            .exchange
                            .as_mut()
                            .filter(|e| e.owner == owner)
                            .ok_or(AppError::Conflict)?;
                        exchange.output.push(Arc::new(ModelItem::Thought {
                            text: body.text,
                            elapsed_seconds: body.elapsed_seconds,
                        }));
                    }
                }
                ("public", "summary") => {
                    use super::compaction::Body;
                    let body = super::compaction::read_body(row, 3)?;
                    match body {
                        Body::LiveFinished {
                            text,
                            covered,
                            through,
                            values,
                            system,
                        } => {
                            let exact = prior_tool
                                .filter(|(_, branch)| *branch == owner)
                                .map(|(cut, _)| cut);
                            if exact != Some(covered) || projection.public_head != Some(through) {
                                return Err(AppError::Forbidden.into());
                            }
                            projection.compact_execution(owner, through, text, values, system)?;
                        }
                        Body::LiveFailed | Body::LiveCancelled => {
                            if !prior_tool.is_some_and(|(_, branch)| branch == owner)
                                || !projection.is_live_tool_boundary(owner)
                            {
                                return Err(AppError::Forbidden.into());
                            }
                        }
                        Body::Finished {
                            text,
                            covered,
                            through,
                            values,
                            system,
                        } => {
                            super::compaction::validate_frozen_context(&values, &system)?;
                            let previous = prior_close
                                .filter(|boundary| boundary.owner == owner)
                                .ok_or(AppError::Forbidden)?;
                            if covered != previous.cut || Some(through) != projection.public_head {
                                return Err(AppError::Forbidden.into());
                            }
                            projection.replace_prefix(text)?;
                            compact_mark = Some((owner, row_cut, "compact_done"));
                        }
                        Body::Failed | Body::Cancelled => {
                            prior_close
                                .filter(|boundary| boundary.owner == owner)
                                .ok_or(AppError::Forbidden)?;
                            let result = if matches!(body, Body::Failed) {
                                "compact_failed"
                            } else {
                                "compact_cancelled"
                            };
                            compact_mark = Some((owner, row_cut, result));
                        }
                    }
                }
                ("public" | "private", "context") => {
                    let body = super::context::read_body(row, 3)?;
                    match body.at {
                        super::context::Anchor::Initial { .. } => {
                            projection.observe(owner, at, visibility == "private", body)?
                        }
                        anchor => {
                            use super::context::Anchor;
                            let (previous, required) = match anchor {
                                Anchor::Inbox {
                                    received_mark_position,
                                } => (received_mark_position, Some(Edge::Inbox)),
                                Anchor::Response {
                                    response_end_position,
                                } => (response_end_position, Some(Edge::Response)),
                                Anchor::Standalone { previous_position } => {
                                    (previous_position, None)
                                }
                                Anchor::Initial { .. } => return Err(AppError::Forbidden.into()),
                            };
                            if (visibility == "private") != body.effect.private()
                                || !prior_edge.is_some_and(|(branch, last, kind)| {
                                    branch == owner
                                        && last
                                            == Cut {
                                                position: previous,
                                                ..row_cut
                                            }
                                        && required.is_none_or(|required| kind == required)
                                })
                                || previous.get().checked_add(1) != Some(at.get())
                            {
                                return Err(AppError::Forbidden.into());
                            }
                            projection.observe_accepted(owner, body)?;
                            edge = Some(Edge::Other);
                        }
                    }
                }
                ("public", "tool") => projection.tool(c, owner, row)?,
                ("mark", "input_accepted") => {
                    projection.accept(c, owner, at, id(row, "execution_id").map_err(db)?)?;
                    edge = Some(Edge::Other);
                }
                ("mark", "inputs_received") => {
                    let execution = id(row, "execution_id").map_err(db)?;
                    projection.receive(c, owner, at, execution)?;
                    edge = Some(Edge::Inbox);
                }
                ("mark", "closed") => {
                    let execution = id::<Uuid>(row, "execution_id").map_err(db)?;
                    let result = row
                        .get_ref("result")
                        .and_then(|v| Ok(v.as_str()?))
                        .map_err(db)?;
                    if let Some((summary_owner, summary_cut, expected)) = compact_mark.take() {
                        if expected != result
                            || summary_owner != owner
                            || summary_cut.span != row_cut.span
                            || summary_cut.position.get().checked_add(1) != Some(at.get())
                        {
                            return Err(AppError::Forbidden.into());
                        }
                        // A failed or cancelled summary is an ordinary visible Item,
                        // not a model-context switch. The retained prefix can be retried.
                        projection.closed = Some(Closed {
                            owner,
                            cut: row_cut,
                            execution,
                        });
                        continue;
                    }
                    if super::result(Some(result)).is_err() {
                        return Err(AppError::Forbidden.into());
                    }
                    if projection
                        .exchange
                        .as_ref()
                        .is_some_and(|e| e.execution != execution || e.owner != owner)
                    {
                        return Err(AppError::Conflict.into());
                    }
                    let done = matches!(result, "done" | "max_tokens");
                    // Unaccepted observations do not survive a failed or recovered run.
                    for (context_owner, observation) in projection.pending_context.drain(..) {
                        if done || context_owner != owner || observation.execution != execution {
                            return Err(AppError::Forbidden.into());
                        }
                    }
                    if done && projection.exchange.is_none() {
                        return Err(AppError::Conflict.into());
                    }
                    projection.finish(Some(done))?;
                    if done {
                        projection.closed = Some(Closed {
                            owner,
                            cut: row_cut,
                            execution,
                        });
                    }
                }
                _ => return Err(AppError::Forbidden.into()),
            }
            confirmed_edge = edge.map(|edge| (owner, row_cut, edge));
            if visibility == "public" {
                projection.public_head = Some(at);
            }
        }
        if previous != Some(last) {
            return Err(AppError::Conflict.into());
        }
    }
    if compact_mark.is_some() || !projection.pending_context.is_empty() {
        return Err(AppError::Forbidden.into());
    }
    Ok(projection)
}

struct Checkpoint {
    owner: BranchId,
    summary: Position,
    close: Cut,
    execution: Uuid,
    text: String,
    values: Vec<ash_core::ContextRecord>,
    system: String,
}

fn checkpoint_in_span(
    c: &Connection,
    scope: BranchScope,
    current: &Span,
    cut: Cut,
) -> Result<Option<Checkpoint>> {
    let Span {
        owner,
        first,
        parent,
    } = *current;
    let mut stmt = c.prepare("SELECT position,body FROM items WHERE session_id=?1 AND branch_id=?2 AND position BETWEEN ?3 AND ?4 AND kind='summary' AND visibility='public' AND body LIKE '{\"phase\":\"finished\"%' ORDER BY position DESC LIMIT 1").map_err(db)?;
    let mut rows = stmt
        .query(params![
            scope.session_id.to_string(),
            owner.to_string(),
            integer(first.get())?,
            integer(cut.position.get())?
        ])
        .map_err(db)?;
    let Some(row) = rows.next().map_err(db)? else {
        return Ok(None);
    };
    let summary = position(row, "position")
        .map_err(db)?
        .ok_or(AppError::Conflict)?;
    let body = super::compaction::read_body(row, 1)?;
    let (text, covered, through, values, system) = match body {
        super::compaction::Body::Finished {
            text,
            covered,
            through,
            values,
            system,
        } => (text, covered, through, values, system),
        _ => return Ok(None),
    };
    let mut close_position = summary.get().checked_add(1).ok_or(AppError::Conflict)?;
    if close_position <= cut.position.get() {
        let companion = c
            .query_row(
                "SELECT body FROM items WHERE session_id=?1 AND branch_id=?2 AND position=?3
             AND kind='summary_baseline' AND visibility='private'",
                params![
                    scope.session_id.to_string(),
                    owner.to_string(),
                    integer(close_position)?
                ],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db)?;
        if let Some(companion) = companion {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Baseline {
                values: Vec<ash_core::ContextRecord>,
                system: String,
            }
            if companion.len() > super::context::MAX_CONTEXT_BODY_BYTES {
                return Err(AppError::PayloadTooLarge.into());
            }
            let companion: Baseline = serde_json::from_str(&companion).map_err(db)?;
            if companion.values != values || companion.system != system {
                return Err(AppError::Forbidden.into());
            }
            close_position = close_position.checked_add(1).ok_or(AppError::Conflict)?;
        }
    }
    if close_position > cut.position.get() {
        return Err(AppError::Conflict.into());
    }
    let close: Cut = Cut {
        span: cut.span,
        position: Position::new(close_position).ok_or(AppError::Conflict)?,
    };
    let (execution, result): (Uuid, String) = c.query_row(
        "SELECT execution_id,result FROM branch_marks WHERE branch_id=?1 AND position=?2 AND kind='closed'",
        params![owner.to_string(), integer(close.position.get())?],
        |row| Ok((id(row,"execution_id")?, row.get("result")?)),
    ).map_err(db)?;
    if result != "compact_done" {
        return Err(AppError::Forbidden.into());
    }
    let covered_first = if covered.span == cut.span && (first..summary).contains(&covered.position)
    {
        first
    } else if parent == Some(covered) && summary == first {
        // A closed exchange and an imported compaction may occupy neighboring
        // spans. Only its exact owning parent cut is an eligible checkpoint.
        let covered_span = span(c, scope, covered)?;
        if covered_span.owner != owner {
            return Err(AppError::Forbidden.into());
        }
        covered_span.first
    } else {
        return Err(AppError::Forbidden.into());
    };
    let (covered_result, last_public, intervening): (Option<String>, Option<i64>, bool) = c
        .query_row(
            "SELECT
               (SELECT result FROM branch_marks WHERE branch_id=?1 AND position=?2 AND kind='closed'),
               (SELECT max(position) FROM items WHERE branch_id=?1 AND visibility='public' AND position BETWEEN ?3 AND ?2),
               EXISTS(SELECT 1 FROM items WHERE branch_id=?1 AND position>?2 AND position<?4)
                 OR EXISTS(SELECT 1 FROM branch_marks WHERE branch_id=?1 AND position>?2 AND position<?4)",
            params![owner.to_string(), integer(covered.position.get())?, integer(covered_first.get())?, integer(summary.get())?],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(db)?;
    if intervening
        || last_public != Some(integer(through.get())?)
        || !matches!(
            covered_result.as_deref(),
            Some("done" | "max_tokens" | "compact_failed" | "compact_cancelled")
        )
    {
        return Err(AppError::Forbidden.into());
    }
    Ok(Some(Checkpoint {
        owner,
        summary,
        close,
        execution,
        text,
        values,
        system,
    }))
}

struct StoredInput {
    id: ItemId,
    source: InputSource,
    slots: Vec<InputSlot>,
}

// Only model requests need a sender label. Receipts and public Items retain the original content.
fn sender_label(source: InputSource) -> Option<Content> {
    Some(Content::Text(match source {
        InputSource::Agent { source } => {
            let sender = match source {
                AgentReference::Item { target } => target.session_id,
                AgentReference::Invocation { target } => target.session_id,
            };
            format!("[agent session_id={sender}]")
        }
        InputSource::AgentFinished { report } => format!(
            "[agent_finished session_id={} execution_id={}]",
            report.session_id, report.execution_id.0
        ),
        InputSource::User | InputSource::ScheduledTask { .. } => return None,
    }))
}

pub(super) fn model_input(source: InputSource, mut input: Input) -> Input {
    if let Some(label) = sender_label(source) {
        input.content.insert(0, label);
    }
    input
}

struct Projection {
    context: ModelContext,
    pending: Option<(BranchId, Position, StoredInput)>,
    exchange: Option<Exchange>,
    pending_context: Vec<(BranchId, super::context::Body)>,
    supplemental: Vec<(Position, StoredInput)>,
    bytes: usize,
    input_bytes: usize,
    // Eligibility follows the latest completed response; a later clean exchange
    // can make earlier failed or incomplete exchanges compactable again.
    compactable: bool,
    closed: Option<Closed>,
    public_head: Option<Position>,
    tool_boundary: Option<(Cut, BranchId)>,
    unknown_effect: bool,
}

impl Projection {
    fn from_checkpoint(checkpoint: Option<Checkpoint>, unknown_effect: bool) -> Result<Self> {
        let mut projection = Self {
            context: ModelContext::default(),
            pending: None,
            exchange: None,
            pending_context: Vec::new(),
            supplemental: Vec::new(),
            bytes: 0,
            input_bytes: 0,
            compactable: true,
            closed: None,
            public_head: None,
            tool_boundary: None,
            unknown_effect,
        };
        if let Some(checkpoint) = checkpoint {
            projection.bytes = checkpoint.text.len()
                + checkpoint.system.len()
                + checkpoint
                    .values
                    .iter()
                    .map(ash_core::ContextRecord::byte_len)
                    .sum::<usize>();
            projection.closed = Some(Closed {
                owner: checkpoint.owner,
                cut: checkpoint.close,
                execution: checkpoint.execution,
            });
            projection.public_head = Some(checkpoint.summary);
            projection.add_bytes(0)?;
            if !checkpoint.system.is_empty() || !checkpoint.values.is_empty() {
                projection.context = projection
                    .context
                    .with_baseline(checkpoint.values, checkpoint.system);
            }
            projection.context = projection.context.with_summary(checkpoint.text);
        }
        Ok(projection)
    }
}

struct Exchange {
    owner: BranchId,
    execution: Uuid,
    consumed: Position,
    input: Input,
    output: Vec<Arc<ModelItem>>,
    response_start: usize,
    incomplete: bool,
    batch: Option<ReplayBatch>,
    tool_call_ids: HashSet<ToolCallId>,
}
struct ReplayBatch {
    count: usize,
    next: usize,
}

impl Exchange {
    fn response_open(&self) -> bool {
        self.response_start != self.output.len()
    }
}

impl Projection {
    fn provider_response(
        &mut self,
        row: &rusqlite::Row<'_>,
        owner: BranchId,
        route: Option<&str>,
        erased: bool,
        ignore_atoms: bool,
    ) -> Result<(bool, bool)> {
        let exchange = self
            .exchange
            .as_ref()
            .filter(|exchange| exchange.owner == owner)
            .ok_or(AppError::Forbidden)?;
        let replay = super::provider::read(
            row,
            exchange.execution,
            exchange.consumed,
            route,
            erased,
            ignore_atoms,
        )?;
        self.add_bytes(replay.bytes)?;
        if ignore_atoms {
            self.context.invalidate_continuations();
            self.exchange
                .as_mut()
                .ok_or(AppError::Conflict)?
                .output
                .retain(|item| !matches!(item.as_ref(), ModelItem::Continuation(_)));
        }
        if !replay.atoms.is_empty() {
            // Recover the acknowledged deterministic baseline before the next
            // execution; replacing it would discard this continuation.
            self.ensure_baseline()?;
        }
        let exchange = self.exchange.as_mut().ok_or(AppError::Conflict)?;
        let tool_batch = if replay.ends_response {
            let start = exchange.response_start;
            if exchange.output.len() - start != replay.public_atoms
                || exchange
                    .batch
                    .as_ref()
                    .is_some_and(|batch| batch.next != batch.count)
            {
                return Err(AppError::Forbidden.into());
            }
            for (offset, (after, continuation)) in replay.atoms.into_iter().enumerate() {
                exchange.output.insert(
                    start + after + offset,
                    Arc::new(ModelItem::Continuation(continuation)),
                );
            }
            exchange.output.push(Arc::new(ModelItem::ResponseEnd));
            exchange.batch.take().is_some()
        } else {
            if exchange.response_open() || exchange.batch.is_some() {
                return Err(AppError::Forbidden.into());
            }
            false
        };
        if replay.ends_response {
            self.context.set_budget_checkpoint(replay.budget);
        }
        if replay.reset {
            self.context.invalidate_continuations();
            exchange
                .output
                .retain(|item| !matches!(item.as_ref(), ModelItem::Continuation(_)));
            exchange.output.push(Arc::new(ModelItem::ContinuationReset));
        }
        exchange.response_start = exchange.output.len();
        Ok((tool_batch, replay.ends_response))
    }

    fn is_live_tool_boundary(&self, owner: BranchId) -> bool {
        self.exchange.as_ref().is_some_and(|exchange| {
            exchange.owner == owner && exchange.batch.is_none() && !exchange.response_open()
        }) && self.pending.is_none()
            && self.pending_context.is_empty()
            && self.supplemental.is_empty()
    }

    fn compact_execution(
        &mut self,
        owner: BranchId,
        through: Position,
        text: String,
        values: Vec<ash_core::ContextRecord>,
        system: String,
    ) -> Result<()> {
        if !self.is_live_tool_boundary(owner) || self.public_head != Some(through) {
            return Err(AppError::Forbidden.into());
        }
        let exchange = self.exchange.as_mut().ok_or(AppError::Conflict)?;
        let items = std::mem::take(&mut exchange.output);
        let count = items.len();
        let continuation = ModelContext::continuation_input();
        let continuation_bytes = continuation.byte_len();
        let mut context = std::mem::take(&mut self.context)
            .with_current(std::mem::replace(&mut exchange.input, continuation), items);
        if context.effective_context().into_updates() != values
            || ash_core::render_system(&values) != system
        {
            return Err(AppError::Forbidden.into());
        }
        // The cut covers every current model atom, but the active identity,
        // consumed cut, and call IDs remain part of the exchange audit.
        let bytes = text.len();
        context.compact_execution(count, text)?;
        self.context = context.without_current();
        exchange.response_start = 0;
        self.bytes = bytes + continuation_bytes;
        self.charge_frozen_baseline()?;
        Ok(())
    }

    fn compaction_boundary(&self) -> Option<Closed> {
        self.closed.filter(|_| {
            self.compactable && !self.unknown_effect && !self.context.history().is_empty()
        })
    }

    fn replace_prefix(&mut self, text: String) -> Result<()> {
        self.bytes = text.len();
        if self.context.baseline().is_some() {
            // The exact covered cut still contains the accepted frozen observation.
            // Derive its effective baseline just like the engine's compaction plan.
            self.context.compact(self.context.history().len(), text)?;
            self.charge_frozen_baseline()?;
        } else {
            self.context = ModelContext::default().with_summary(text);
        }
        Ok(())
    }

    fn ensure_baseline(&mut self) -> Result<()> {
        if self.context.baseline().is_none() {
            let system = ash_core::render_system(&[]);
            self.add_bytes(system.len())?;
            self.context.reset_baseline(vec![], system);
        }
        Ok(())
    }

    fn charge_frozen_baseline(&mut self) -> Result<()> {
        let records = self.context.baseline().into_iter().flatten();
        let bytes = records.map(ash_core::ContextRecord::byte_len).fold(
            self.context.system().map_or(0, str::len),
            usize::saturating_add,
        );
        self.add_bytes(bytes)
    }

    fn add_bytes(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > MAX_PREFIX_BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(())
    }

    fn add_input_bytes(&mut self, bytes: usize) -> Result<()> {
        self.input_bytes = self.input_bytes.saturating_add(bytes);
        if self.input_bytes > MAX_REPLAY_INPUT_BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        if bytes <= MAX_SHARED_INPUT_BYTES {
            self.add_bytes(bytes)?;
        }
        Ok(())
    }

    fn tool(&mut self, c: &Connection, owner: BranchId, row: &rusqlite::Row<'_>) -> Result<()> {
        let (member, mut call, bytes) = super::tool::replay_call(row, 3)?;
        self.add_bytes(bytes)?;
        let slots = row
            .get_ref("tool_attachments")
            .and_then(|value| Ok(value.as_str()?))
            .map_err(db)?;
        if slots.len() > 6 * MAX_PREFIX_BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        let slots =
            serde_json::from_str::<Vec<InputSlot>>(slots).map_err(|_| AppError::Forbidden)?;
        if !slots.is_empty() {
            let result = call.result.as_mut().map_err(|_| AppError::Forbidden)?;
            let item = id(row, "id").map_err(db)?;
            result.attachments = load_slots(
                c,
                item,
                slots,
                (MAX_REPLAY_INPUT_BYTES - self.input_bytes).min(MAX_INPUT_BYTES),
            )?;
            self.add_input_bytes(result.attachments.iter().map(content_payload).sum())?;
        }
        let exchange = self
            .exchange
            .as_mut()
            .filter(|e| e.owner == owner)
            .ok_or(AppError::Forbidden)?;
        if !(1..=MAX_TOOL_BATCH).contains(&member.count)
            || !exchange.tool_call_ids.insert(call.id.clone())
        {
            return Err(AppError::Forbidden.into());
        }
        let batch = exchange.batch.get_or_insert(ReplayBatch {
            count: member.count,
            next: 0,
        });
        if member.count != batch.count || member.index != batch.next || batch.next >= batch.count {
            return Err(AppError::Forbidden.into());
        }
        exchange.output.push(Arc::new(ModelItem::ToolCall(call)));
        batch.next += 1;
        Ok(())
    }

    fn message(
        &mut self,
        owner: BranchId,
        at: Position,
        item: ItemId,
        body: TextBody,
    ) -> Result<()> {
        if !self.supplemental.is_empty() && matches!(&body, TextBody::Assistant { .. }) {
            return Err(AppError::Forbidden.into());
        }
        match body {
            input @ (TextBody::User { .. }
            | TextBody::Agent { .. }
            | TextBody::AgentFinished { .. }
            | TextBody::ScheduledTask { .. }) => {
                let (source, submission, slots) = input.into_input().ok_or(AppError::Forbidden)?;
                if submission.original_branch_id != owner {
                    return Err(AppError::Forbidden.into());
                }
                let input = StoredInput {
                    id: item,
                    source,
                    slots,
                };
                if self
                    .exchange
                    .as_ref()
                    .is_some_and(|exchange| exchange.owner == owner)
                {
                    if self.supplemental.len() >= super::QUEUE_WINDOW
                        || self.supplemental.last().is_some_and(|(previous, _)| {
                            previous.get().checked_add(1) != Some(at.get())
                        })
                    {
                        return Err(AppError::Forbidden.into());
                    }
                    self.supplemental.push((at, input));
                } else {
                    // A fixed ancestor cut may omit the previous closure.
                    self.finish(None)?;
                    self.pending = Some((owner, at, input));
                }
            }
            TextBody::Assistant {
                incomplete: true, ..
            } => {
                self.pending = None;
                self.mark_incomplete(owner);
            }
            TextBody::Assistant {
                text,
                incomplete: false,
            } => {
                self.pending = None;
                self.add_bytes(text.len())?;
                let exchange = self
                    .exchange
                    .as_mut()
                    .filter(|e| e.owner == owner)
                    .ok_or(AppError::Conflict)?;
                exchange.output.push(Arc::new(ModelItem::Text(text)));
            }
        }
        Ok(())
    }

    fn observe(
        &mut self,
        owner: BranchId,
        at: Position,
        private: bool,
        body: super::context::Body,
    ) -> Result<()> {
        let (branch, claimed, _) = self.pending.as_ref().ok_or(AppError::Forbidden)?;
        let count = self.pending_context.len() as u64;
        if self.exchange.is_some()
            || *branch != owner
            || body.claimed_position() != Some(*claimed)
            || count >= super::context::MAX_INITIAL_CONTEXT_ITEMS
            || claimed.get().checked_add(count + 1) != Some(at.get())
            || body.effect.is_baseline() != private
            || (private && (count != 0 || self.context.baseline().is_some()))
            || self
                .pending_context
                .last()
                .is_some_and(|(branch, previous)| {
                    *branch != owner || previous.execution != body.execution
                })
        {
            return Err(AppError::Forbidden.into());
        }
        self.pending_context.push((owner, body));
        Ok(())
    }

    fn observe_accepted(&mut self, owner: BranchId, body: super::context::Body) -> Result<()> {
        let super::context::Effect::Updates {
            updates,
            reset_continuation,
        } = body.effect
        else {
            return Err(AppError::Forbidden.into());
        };
        self.ensure_baseline()?;
        for update in &updates {
            self.add_bytes(update.byte_len())?;
        }
        if reset_continuation {
            self.context.invalidate_continuations();
        }
        let exchange = self
            .exchange
            .as_mut()
            .filter(|exchange| {
                exchange.owner == owner
                    && exchange.execution == body.execution
                    && !exchange.response_open()
            })
            .ok_or(AppError::Forbidden)?;
        exchange.output.extend(
            updates
                .into_iter()
                .map(|update| Arc::new(ModelItem::Context(update))),
        );
        if reset_continuation {
            exchange
                .output
                .retain(|item| !matches!(item.as_ref(), ModelItem::Continuation(_)));
            exchange.output.push(Arc::new(ModelItem::ContinuationReset));
        }
        exchange.response_start = exchange.output.len();
        Ok(())
    }

    fn accept(
        &mut self,
        c: &Connection,
        owner: BranchId,
        at: Position,
        execution: Uuid,
    ) -> Result<()> {
        let (input_owner, claimed, stored) = self.pending.take().ok_or(AppError::Conflict)?;
        let observations = std::mem::take(&mut self.pending_context);
        let expected = claimed.get().checked_add(1 + observations.len() as u64);
        if self.exchange.is_some() || input_owner != owner || expected != Some(at.get()) {
            return Err(AppError::Conflict.into());
        }
        let input = self.replay_input(c, stored)?;
        let mut output = Vec::new();
        for (context_owner, body) in observations {
            if context_owner != owner || body.execution != execution {
                return Err(AppError::Conflict.into());
            }
            match body.effect {
                super::context::Effect::Baseline { values, system } => {
                    self.context.reset_baseline(values, system);
                    self.charge_frozen_baseline()?;
                }
                super::context::Effect::Updates { updates, .. } => {
                    self.ensure_baseline()?;
                    for update in updates {
                        self.add_bytes(update.byte_len())?;
                        output.push(Arc::new(ModelItem::Context(update)));
                    }
                }
            }
        }
        let response_start = output.len();
        self.exchange = Some(Exchange {
            owner,
            execution,
            consumed: claimed,
            input,
            output,
            response_start,
            incomplete: false,
            batch: None,
            tool_call_ids: HashSet::new(),
        });
        Ok(())
    }

    fn receive(
        &mut self,
        c: &Connection,
        owner: BranchId,
        at: Position,
        execution: Uuid,
    ) -> Result<()> {
        let exchange = self
            .exchange
            .as_ref()
            .filter(|e| e.owner == owner && e.execution == execution)
            .ok_or(AppError::Forbidden)?;
        let consumed = self
            .supplemental
            .last()
            .map(|(position, _)| *position)
            .filter(|position| position.get().checked_add(1) == Some(at.get()))
            .ok_or(AppError::Forbidden)?;
        if exchange.response_open() {
            return Err(AppError::Forbidden.into());
        }
        let mut items = Vec::with_capacity(self.supplemental.len());
        for (_, stored) in std::mem::take(&mut self.supplemental) {
            let input = self.replay_input(c, stored)?;
            items.push(Arc::new(ModelItem::Input(Arc::new(input))));
        }
        let exchange = self.exchange.as_mut().ok_or(AppError::Conflict)?;
        exchange.consumed = consumed;
        exchange.output.extend(items);
        exchange.response_start = exchange.output.len();
        Ok(())
    }

    fn replay_input(&mut self, c: &Connection, stored: StoredInput) -> Result<Input> {
        let remaining = MAX_REPLAY_INPUT_BYTES - self.input_bytes;
        let input = load_input(c, stored.id, stored.slots, remaining.min(MAX_INPUT_BYTES))?;
        let input = model_input(stored.source, input);
        self.add_input_bytes(input_payload(&input))?;
        Ok(input)
    }

    fn mark_incomplete(&mut self, owner: BranchId) {
        if let Some(exchange) = self
            .exchange
            .as_mut()
            .filter(|exchange| exchange.owner == owner)
        {
            exchange.incomplete = true;
        }
    }

    fn finish(&mut self, closed: Option<bool>) -> Result<()> {
        let done = closed == Some(true);
        if !self.supplemental.is_empty() {
            return Err(AppError::Forbidden.into());
        }
        if self.pending.take().is_some() || (!done && self.exchange.is_some()) {
            self.compactable = false;
        }
        if let Some(mut exchange) = self.exchange.take() {
            // Only a fixed cut may end within an otherwise-confirmed response.
            // Failed executions do not promote an unsealed response or invent its end.
            if closed.is_some() && exchange.response_open() {
                if done {
                    return Err(AppError::Forbidden.into());
                }
                exchange.output.truncate(exchange.response_start);
            }
            if !done {
                exchange
                    .output
                    .retain(|item| !matches!(item.as_ref(), ModelItem::Continuation(_)));
            }
            let latest_public_atom = exchange.output.iter().rev().find(|item| {
                !matches!(
                    item.as_ref(),
                    ModelItem::ResponseEnd
                        | ModelItem::Continuation(_)
                        | ModelItem::ContinuationReset
                )
            });
            self.compactable = done
                && !exchange.incomplete
                && latest_public_atom
                    .is_some_and(|item| matches!(item.as_ref(), ModelItem::Text(_)));
            self.context.push(exchange.input, exchange.output);
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn ordered_replay_does_not_invent_a_response_end_at_a_fixed_cut() {
    use super::{tests::idle_queued_fixture, ProviderResponse, SessionOwner};
    use ash_core::ToolOutput;

    let (mut c, scope) = idle_queued_fixture();
    c.execute_batch("CREATE TABLE item_images(item_id TEXT,content_index INTEGER,data BLOB,PRIMARY KEY(item_id,content_index));").unwrap();
    let attachments = vec![
        Content::Text("original slot zero".into()),
        Content::Image {
            media_type: "image/png".into(),
            data: Arc::from([0, 128, 255]),
        },
    ];
    let mut owner = SessionOwner::load(&mut c, scope).unwrap();
    let id = |n| ItemId::from(Uuid::from_u128(n));
    owner
        .send_text(
            &mut c,
            scope,
            id(1),
            ash_core::InputMode::Followup,
            "fixture input",
        )
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, scope, id(1)).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let mut results = Vec::new();
    for n in [2, 4] {
        owner
            .start_tool(
                &mut c,
                execution,
                id(n),
                ToolCallId::from_provider(format!("fixture-{n}")),
                "add".into(),
            )
            .unwrap();
        owner
            .run_tool(&c, execution, id(n), serde_json::json!({}))
            .unwrap();
        owner
            .start_assistant_text(&mut c, execution, id(n + 1), "interleaved")
            .unwrap();
        let output = if n == 2 {
            ToolOutput::with_attachments("fixture result", attachments.clone())
        } else {
            ToolOutput::from("fixture result")
        };
        results.push((id(n), Ok(output)));
    }
    let (end, through) = owner
        .confirm_response(
            &mut c,
            execution,
            &results,
            ProviderResponse {
                usage_delta: Default::default(),
                id: id(6),
                atoms: vec![],
                reset: false,
                ends_response: true,
                budget: None,
            },
        )
        .unwrap();
    let first_tool = c
        .query_row(
            "SELECT position FROM items WHERE id=?1",
            [id(2).to_string()],
            |row| position(row, "position"),
        )
        .unwrap()
        .unwrap();
    let early = Cut {
        position: first_tool,
        ..end
    };
    let prefix = replay(&c, scope, Some(early)).unwrap().context;
    assert!(matches!(
        project(&c, scope, Some(early), &Input::user("next")),
        Err(ash_core::AshError::App(AppError::Forbidden))
    ));
    assert!(
        matches!(prefix.history(), [(_, items)] if matches!(items.as_slice(), [item] if matches!(item.as_ref(), ModelItem::ToolCall(_))))
    );

    let attachment = super::attachment(&c, scope, id(2), 1).unwrap();
    assert_eq!(attachment.media_type, "image/png");
    assert_eq!(attachment.data.as_ref(), [0, 128, 255]);
    assert!(matches!(
        super::attachment(&c, scope, id(2), 0),
        Err(ash_core::AshError::App(AppError::NotFound))
    ));

    let through = through.unwrap();
    require_live_compaction_cut(&c, scope, execution, end, through).unwrap();
    let sealed = project(&c, scope, Some(end), &Input::user("next")).unwrap();
    let [(_, items)] = sealed.history() else {
        panic!("missing confirmed response")
    };
    assert!(matches!(items.as_slice(), [one, text, two, tail, end]
        if matches!(one.as_ref(), ModelItem::ToolCall(call) if call.result.as_ref().unwrap().attachments == attachments)
        && matches!(two.as_ref(), ModelItem::ToolCall(_))
        && matches!(text.as_ref(), ModelItem::Text(_))
        && matches!(tail.as_ref(), ModelItem::Text(_))
        && matches!(end.as_ref(), ModelItem::ResponseEnd)));
}
