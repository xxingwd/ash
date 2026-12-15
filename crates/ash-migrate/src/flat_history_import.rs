//! Stage confirmed schema-47 conversation facts, using the planner's exact cuts.
use super::{
    flat_context_import::{self, Edge},
    flat_ingress_import, flat_output_import,
    flat_session_plan::{Cut, Item, Placement, Plan, ProviderFloor, Span},
    flat_summary_import,
};
use ash_core::{
    BranchId, ItemBody, ItemId, MessageContent, MessageSource, SessionId, StopReason, Turn,
    TurnCursor, TurnId, TurnKind, TurnResult, TurnState, Usage,
};
use rusqlite::{params, Connection, Transaction};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    ops::Range,
};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("no equivalent confirmed Item representation for execution {0}")]
    Execution(TurnId),
    #[error("no equivalent confirmed Item representation for source Item {0}")]
    Item(ItemId),
    #[error("cannot preserve the branch cut for {0}")]
    Cut(BranchId),
    #[error("usage exceeds the supported range for session {0}")]
    Usage(SessionId),
    #[error(transparent)]
    Input(#[from] flat_ingress_import::Error),
    #[error("cannot preserve source output Item {0}: {1}")]
    Output(ItemId, #[source] flat_output_import::Error),
    #[error("cannot preserve source summary Item {0}: {1}")]
    Summary(ItemId, #[source] flat_summary_import::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
type Result<T> = std::result::Result<T, Error>;

type Items<'a> = Vec<(i64, ItemId, &'a Item)>;

/// This stage is all-or-nothing with foundation, ingress, and ledger staging.
/// A stopped snapshot can seal proven in-flight conversations as interrupted.
/// No execution owner or dispatch grant is installed.
pub(super) fn stage(source: &Connection, tx: &Transaction<'_>, plan: &Plan) -> Result<()> {
    let mut turns = BTreeMap::new();
    let mut query =
        source.prepare("SELECT * FROM turns WHERE state_kind IN ('running','finished')")?;
    for row in query.query_map([], super::turn_storage::turn_row)? {
        let turn = row?;
        if !plan.excluded_channel_sessions.contains(&turn.session_id) {
            if !plan.ends.contains_key(&turn.id) && !plan.interrupted.contains_key(&turn.id) {
                return Err(Error::Execution(turn.id));
            }
            turns.insert(turn.id, turn);
        }
    }
    let mut provider_query = source.prepare("SELECT provider FROM items WHERE id=?1")?;
    let mut item_query = source.prepare("SELECT * FROM items WHERE id=?1")?;
    let mut by_span: BTreeMap<i64, Items<'_>> = BTreeMap::new();
    for (&id, item) in &plan.items {
        if let Placement::Positioned {
            cut: Cut(span, position),
            ..
        } = item.placement
        {
            by_span.entry(span).or_default().push((position, id, item));
        }
    }
    let mut usage = BTreeMap::<SessionId, Usage>::new();
    let mut public = BTreeMap::<i64, Vec<i64>>::new();
    let mut first_spans = BTreeMap::new();
    let mut incomplete_cuts = BTreeMap::new();
    let mut contexts = flat_context_import::History::default();
    let mut closed = BTreeMap::<i64, &'static str>::new();
    let ends: BTreeMap<_, _> = plan
        .ends
        .iter()
        .chain(&plan.interrupted)
        .map(|(turn, cut)| (cut.0, *turn))
        .collect();
    for span in &plan.spans {
        let turn_id = ends.get(&span.id).ok_or(Error::Cut(span.owner))?;
        let turn = turns.get(turn_id).ok_or(Error::Execution(*turn_id))?;
        if let Some(parent) = span.parent {
            check_cut(plan, &incomplete_cuts, span.owner, parent)?;
        }
        first_spans.entry(span.owner).or_insert(span.parent);
        let mut items = by_span.remove(&span.id).unwrap_or_default();
        items.sort_unstable_by_key(|(position, _, _)| *position);
        let sid = turn.session_id.to_string();
        let bid = turn.branch_id.to_string();
        tx.execute(
            "INSERT INTO history_spans(id,session_id,owner_branch_id,first_position,last_position,parent_span_id,parent_position)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![span_id(span.id),sid,bid,span.first,span.last,span.parent.map(|cut|span_id(cut.0)),span.parent.map(|cut|cut.1)],
        )?;
        if let TurnState::Finished {
            execution: TurnKind::Compaction,
            usage: measured,
            ..
        } = turn.state
        {
            let summary = stage_summary(
                tx,
                turn,
                span,
                &items,
                plan,
                &public,
                &closed,
                &mut contexts,
                &mut item_query,
                &mut provider_query,
            )?;
            public.insert(span.id, vec![span.first]);
            incomplete_cuts.insert(
                span.id,
                Vec::from_iter(std::iter::once(span.first..span.last)),
            );
            closed.insert(span.id, summary);
            let total = usage.entry(turn.session_id).or_default();
            *total = add_usage(*total, measured).ok_or(Error::Usage(turn.session_id))?;
            continue;
        }
        if plan.interrupted.contains_key(&turn.id) {
            tx.execute(
                "UPDATE sessions SET dispatch_state='paused' WHERE id=?1",
                [&sid],
            )?;
        }
        let replay = Execution::new(turn, plan, &items)?;
        let (mut batches, mut unfinished) = tool_batches(turn.id, &items)?;
        let execution = turn.id.to_string();
        let mut at_public = Vec::new();
        let mut atoms = 0usize;
        let mut sealed = false;
        let mut edge = None;
        let mut has_baseline = contexts.at(plan, span.parent).is_some();
        if let Some(accept) = replay.accept {
            if accept > span.first + 1 {
                unfinished.push(span.first..accept);
            }
            tx.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id) VALUES(?1,?2,'input_accepted',?3)",params![bid,accept,execution])?;
        }
        let mut inbox_start = None;
        let mut consumed = replay.accept.map(|_| span.first);
        for (position, id, item) in items {
            if inbox_start.is_some()
                && !matches!(
                    item.body,
                    ItemBody::Message {
                        submission: Some(_),
                        ..
                    }
                )
            {
                return Err(Error::Item(id));
            }
            let imported_provider = if item.provider.is_some() {
                Some(provider_query.query_row([id.to_string()], |row| row.get::<_, String>(0))?)
            } else {
                None
            };
            let previous = edge.take();
            match &item.body {
                ItemBody::ContextBaseline { .. } | ItemBody::Context { .. } => {
                    let initial = replay.accept.is_some_and(|accept| position < accept);
                    if matches!(item.body, ItemBody::ContextBaseline { .. }) {
                        if !initial || has_baseline || position != span.first + 1 {
                            return Err(Error::Item(id));
                        }
                        has_baseline = true;
                    } else if !has_baseline {
                        return Err(Error::Item(id));
                    }
                    let anchor = if initial {
                        Edge::Initial(span.first)
                    } else {
                        previous
                            .filter(|(at, _)| *at + 1 == position)
                            .map(|(_, edge)| edge)
                            .ok_or(Error::Item(id))?
                    };
                    let context = flat_context_import::project(turn.id, anchor, &item.body)
                        .ok_or(Error::Item(id))?;
                    let (visibility, preview) = if context.private {
                        ("private", None)
                    } else {
                        at_public.push(position);
                        ("public", Some("\"Workspace label updated\""))
                    };
                    tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,imported_provider)
                        VALUES(?1,?2,?3,?4,'context',?5,?6,?7,?8)",params![id.to_string(),sid,bid,position,visibility,context.encoded,preview,imported_provider])?;
                    contexts.push(span.id, position, &item.body);
                    let next_anchor = replay
                        .accept
                        .filter(|&accept| initial && position + 1 == accept)
                        .unwrap_or(position);
                    edge = Some((next_anchor, Edge::Standalone(next_anchor)));
                }
                ItemBody::Message {
                    submission: Some(_),
                    ..
                } => {
                    if position != span.first && (!sealed || atoms != 0) {
                        return Err(Error::Item(id));
                    }
                    flat_ingress_import::stage_positioned(
                        tx,
                        plan,
                        id,
                        item,
                        position,
                        imported_provider.as_deref(),
                    )?;
                    if position == span.first {
                        edge = replay
                            .accept
                            .map(|accept| (accept, Edge::Standalone(accept)));
                    } else {
                        let first = *inbox_start.get_or_insert(position);
                        if let Some(Cut(_, mark)) = plan.received.get(&id) {
                            tx.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id) VALUES(?1,?2,'inputs_received',?3)", params![bid,mark,execution])?;
                            unfinished.push(first..*mark);
                            inbox_start = None;
                            consumed = Some(position);
                            edge = Some((*mark, Edge::Inbox(*mark)));
                        }
                    }
                    at_public.push(position);
                }
                ItemBody::Message {
                    source: MessageSource::Assistant,
                    content,
                    submission: None,
                    reply_to: None,
                } => {
                    let [MessageContent::Text { text }] = content.as_slice() else {
                        return Err(Error::Item(id));
                    };
                    if text.is_empty() || text.len() > 128 * 1024 {
                        return Err(Error::Item(id));
                    }
                    let end = text.floor_char_boundary(text.len().min(64 * 1024));
                    let body = json!({"source":"assistant","text":text,"incomplete":false});
                    let preview = json!({"source":"assistant","text":&text[..end],"truncated":end < text.len(),"incomplete":false});
                    tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,imported_provider)
                        VALUES(?1,?2,?3,?4,'message','public',?5,?6,?7)", params![id.to_string(),sid,bid,position,body.to_string(),preview.to_string(),imported_provider])?;
                    at_public.push(position);
                    atoms += 1;
                }
                ItemBody::Reasoning { .. } | ItemBody::Tool { .. } => {
                    let output = flat_output_import::project(&item.body, batches.remove(&id))
                        .map_err(|error| Error::Output(id, error))?
                        .ok_or(Error::Item(id))?;
                    tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,tool_attachments,imported_provider)
                        VALUES(?1,?2,?3,?4,?5,'public',?6,?7,?8,?9)", params![id.to_string(),sid,bid,position,output.kind,output.body,output.preview,output.tool_attachments,imported_provider])?;
                    for (index, data) in output.images {
                        tx.execute(
                            "INSERT INTO item_images VALUES(?1,?2,?3)",
                            params![id.to_string(), index, data.as_ref()],
                        )?;
                    }
                    at_public.push(position);
                    atoms += usize::from(
                        !matches!(&item.body, ItemBody::Reasoning { text, .. } if text.is_empty()),
                    );
                }
                ItemBody::ResponseEnd { .. } | ItemBody::ContinuationReset => {
                    let (ends, budget) = match &item.body {
                        ItemBody::ResponseEnd { budget } => (
                            true,
                            budget.as_ref().map(serde_json::to_string).transpose()?,
                        ),
                        _ if atoms == 0 => (false, None),
                        _ => return Err(Error::Item(id)),
                    };
                    if budget.as_ref().is_some_and(|budget| budget.len() > 1024) {
                        return Err(Error::Item(id));
                    }
                    let body = json!({"execution":execution,"consumed":consumed.ok_or(Error::Item(id))?,"public_atoms":atoms,"reset":!ends,"ends_response":ends});
                    tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,provider,response_budget,imported_provider)
                        VALUES(?1,?2,?3,?4,'provider_response','private',?5,'[]',?6,?7)", params![id.to_string(),sid,bid,position,body.to_string(),budget,imported_provider])?;
                    atoms = 0;
                    sealed |= ends;
                    edge = Some((
                        position,
                        if ends {
                            Edge::Response(position)
                        } else {
                            Edge::Standalone(position)
                        },
                    ));
                }
                _ => return Err(Error::Item(id)),
            }
        }
        if inbox_start.is_some()
            || consumed != replay.consumed
            || atoms != 0
            || (!sealed && matches!(replay.result, "done" | "max_tokens"))
        {
            return Err(Error::Execution(turn.id));
        }
        if plan.interrupted.contains_key(&turn.id) {
            let at = span.last - 1;
            tx.execute(
                "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
                VALUES(?1,?2,?3,?4,'error','public','interrupted','interrupted')",
                params![ItemId::new().to_string(), sid, bid, at],
            )?;
            at_public.push(at);
        }
        tx.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id,result) VALUES(?1,?2,'closed',?3,?4)", params![bid,span.last,execution,replay.result])?;
        incomplete_cuts.insert(span.id, unfinished);
        public.insert(span.id, at_public);
        closed.insert(span.id, replay.result);
        let total = usage.entry(turn.session_id).or_default();
        *total = add_usage(*total, replay.usage).ok_or(Error::Usage(turn.session_id))?;
    }
    install_heads(
        tx,
        plan,
        &first_spans,
        &incomplete_cuts,
        &public,
        &closed,
        &usage,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "summary import borrows the source queries and the current branch history"
)]
fn stage_summary<'a>(
    tx: &Transaction<'_>,
    turn: &Turn,
    span: &Span,
    items: &[(i64, ItemId, &'a Item)],
    plan: &Plan,
    public: &BTreeMap<i64, Vec<i64>>,
    closed: &BTreeMap<i64, &'static str>,
    contexts: &mut flat_context_import::History<'a>,
    items_query: &mut rusqlite::Statement<'_>,
    provider_query: &mut rusqlite::Statement<'_>,
) -> Result<&'static str> {
    let invalid = || Error::Execution(turn.id);
    let (first, rest) = items.split_first().ok_or_else(invalid)?;
    let (position, id, _) = *first;
    let Cut(parent, at) = span.parent.ok_or_else(invalid)?;
    let previous = &plan.spans[(parent - 1) as usize];
    let TurnState::Finished {
        parent: Some(TurnCursor::EndOfTurn { turn_id }),
        consumed_through: None,
        ..
    } = turn.state
    else {
        return Err(invalid());
    };
    if position != span.first
        || at + 1 != position
        || at != previous.last
        || plan.ends.get(&turn_id) != span.parent.as_ref()
    {
        return Err(invalid());
    }
    let through = *public
        .get(&parent)
        .and_then(|positions| positions.last())
        .ok_or_else(invalid)?;
    let summary = items_query.query_row([id.to_string()], super::turn_storage::item_row)?;
    let raw = summary
        .provider
        .as_ref()
        .map(|_| provider_query.query_row([id.to_string()], |row| row.get::<_, String>(0)))
        .transpose()?;
    let covered_result = *closed.get(&parent).ok_or_else(invalid)?;
    if matches!(
        &summary.body,
        ItemBody::Summary {
            progress: ash_core::ItemSummary::Failed { .. }
                | ash_core::ItemSummary::Cancelled { .. }
        }
    ) {
        if !rest.is_empty()
            || previous.owner != span.owner
            || !matches!(
                covered_result,
                "done" | "max_tokens" | "compact_failed" | "compact_cancelled"
            )
        {
            return Err(invalid());
        }
        let output = flat_summary_import::project_terminal(turn, &summary, raw.as_deref())
            .map_err(|error| Error::Summary(id, error))?;
        tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,imported_provider,summary_elapsed_seconds,imported_summary_failure)
            VALUES(?1,?2,?3,?4,'summary','public',?5,?6,?7,?8,?9)",params![output.id.to_string(),turn.session_id.to_string(),turn.branch_id.to_string(),position,output.body,output.preview,output.imported_provider,output.elapsed_seconds,output.original_failure])?;
        return close_summary(tx, turn, span, output.closure_result);
    }
    let mut derived = None;
    let (values, system) = match rest {
        [] => {
            let values = contexts
                .at(plan, span.parent)
                .unwrap_or_default()
                .into_updates();
            let system = ash_core::render_system(&values);
            let (values, system) = derived.insert((values, system));
            (values.as_slice(), system.as_str())
        }
        [(at, base_id, base)] if *at == position + 1 => {
            let ItemBody::ContextBaseline { values, system } = &base.body else {
                return Err(Error::Item(*base_id));
            };
            let imported = base
                .provider
                .as_ref()
                .map(|_| {
                    provider_query.query_row([base_id.to_string()], |row| row.get::<_, String>(0))
                })
                .transpose()?;
            let body = json!({"values":values,"system":system}).to_string();
            if body.len() > 512 * 1024 {
                return Err(Error::Item(*base_id));
            }
            tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,imported_provider)
                VALUES(?1,?2,?3,?4,'summary_baseline','private',?5,?6)",params![base_id.to_string(),turn.session_id.to_string(),turn.branch_id.to_string(),at,body,imported])?;
            contexts.push(span.id, *at, &base.body);
            (values.as_slice(), system.as_str())
        }
        _ => return Err(invalid()),
    };
    let covered = flat_summary_import::Cut {
        span: Uuid::from_u128(parent as u128),
        position: at,
    };
    let output = flat_summary_import::project(flat_summary_import::Input {
        turn,
        summary: &summary,
        covered,
        covered_owner: previous.owner,
        through,
        span_parent: Some(covered),
        covered_result,
        intervening: false,
        baseline: flat_summary_import::Baseline { values, system },
        raw_provider: raw.as_deref(),
    })
    .map_err(|error| Error::Summary(id, error))?;
    tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,imported_provider,summary_elapsed_seconds)
        VALUES(?1,?2,?3,?4,'summary','public',?5,?6,?7,?8)",params![output.id.to_string(),turn.session_id.to_string(),turn.branch_id.to_string(),position,output.body,output.preview,output.imported_provider,output.elapsed_seconds])?;
    close_summary(tx, turn, span, output.closure_result)
}

fn close_summary(
    tx: &Transaction<'_>,
    turn: &Turn,
    span: &Span,
    result: &'static str,
) -> Result<&'static str> {
    tx.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id,result) VALUES(?1,?2,'closed',?3,?4)",
        params![turn.branch_id.to_string(),span.last,turn.id.to_string(),result])?;
    Ok(result)
}

type ToolBatches = (BTreeMap<ItemId, (usize, usize)>, Vec<Range<i64>>);

fn tool_batches(turn: TurnId, items: &[(i64, ItemId, &Item)]) -> Result<ToolBatches> {
    let mut batches = BTreeMap::new();
    let mut ranges = Vec::new();
    let mut pending = Vec::new();
    let mut calls = HashSet::new();
    for &(position, id, item) in items {
        match &item.body {
            ItemBody::Tool { call_id, .. } => {
                if !calls.insert(call_id) {
                    return Err(Error::Item(id));
                }
                pending.push((position, id));
            }
            ItemBody::ResponseEnd { .. } => {
                if let Some(&(first, _)) = pending.first() {
                    ranges.push(first..position);
                }
                let count = pending.len();
                batches.extend(
                    pending
                        .drain(..)
                        .enumerate()
                        .map(|(index, (_, id))| (id, (index, count))),
                );
            }
            _ => {}
        }
    }
    if !pending.is_empty() {
        return Err(Error::Execution(turn));
    }
    Ok((batches, ranges))
}

struct Execution {
    accept: Option<i64>,
    consumed: Option<i64>,
    result: &'static str,
    usage: Usage,
}

impl Execution {
    fn new(turn: &Turn, plan: &Plan, items: &[(i64, ItemId, &Item)]) -> Result<Self> {
        let invalid = || Error::Execution(turn.id);
        let (consumed, usage, result) = match &turn.state {
            TurnState::Finished {
                execution: TurnKind::Conversation,
                consumed_through,
                usage,
                result,
                ..
            } => {
                let result = match result {
                    TurnResult::Stopped(StopReason::EndTurn) => "done",
                    TurnResult::Stopped(StopReason::MaxTokens) => "max_tokens",
                    TurnResult::Cancelled => "cancelled",
                    TurnResult::Interrupted => "interrupted",
                    _ => return Err(invalid()),
                };
                (*consumed_through, *usage, result)
            }
            TurnState::Running {
                execution: TurnKind::Conversation,
                consumed_through,
                usage,
                ..
            } if plan.interrupted.contains_key(&turn.id) => {
                (*consumed_through, *usage, "interrupted")
            }
            _ => return Err(invalid()),
        };
        let (first, _, item) = items.first().ok_or_else(invalid)?;
        if !matches!(&item.body, ItemBody::Message { submission:Some(_), source, .. } if !matches!(source,MessageSource::Assistant))
        {
            return Err(invalid());
        }
        let (accept, consumed) = if let Some(consumed) = consumed {
            let accept = plan
                .accepted
                .get(&turn.id)
                .filter(|cut| (first + 1..=first + 5).contains(&cut.1))
                .ok_or_else(invalid)?
                .1;
            let consumed = items
                .iter()
                .find(|(_, id, _)| *id == consumed)
                .map(|(position, _, _)| *position)
                .ok_or_else(invalid)?;
            (Some(accept), Some(consumed))
        } else if items.len() == 1 && matches!(result, "interrupted" | "cancelled") {
            (None, None)
        } else {
            return Err(invalid());
        };
        Ok(Self {
            accept,
            consumed,
            result,
            usage,
        })
    }
}

fn add_usage(first: Usage, more: Usage) -> Option<Usage> {
    Some(Usage {
        input_tokens: first.input_tokens.checked_add(more.input_tokens)?,
        output_tokens: first.output_tokens.checked_add(more.output_tokens)?,
        generation_ms: first.generation_ms.checked_add(more.generation_ms)?,
    })
}

fn span_id(id: i64) -> String {
    Uuid::from_u128(id as u128).to_string()
}

fn install_heads(
    tx: &Transaction<'_>,
    plan: &Plan,
    first_spans: &BTreeMap<BranchId, Option<Cut>>,
    incomplete_cuts: &BTreeMap<i64, Vec<Range<i64>>>,
    public: &BTreeMap<i64, Vec<i64>>,
    closed: &BTreeMap<i64, &'static str>,
    usage: &BTreeMap<SessionId, Usage>,
) -> Result<()> {
    for (&id, branch) in &plan.branches {
        let floor = match &branch.provider_floor {
            None => None,
            Some(ProviderFloor::Fixed(cut)) => Some(cut.1),
            Some(ProviderFloor::Running { turn, through })
                if plan.interrupted.get(turn).copied() == branch.head =>
            {
                through.map(|cut| cut.1)
            }
            Some(ProviderFloor::Running { .. }) => return Err(Error::Cut(id)),
        };
        // The original fork must be represented by the installed parent path,
        // or by the inherited head for a branch that has not appended anything.
        if let Some(fork) = branch.fork {
            let inherited = first_spans.get(&id).copied().unwrap_or(branch.head);
            if inherited != Some(fork) {
                return Err(Error::Cut(id));
            }
        }
        for cut in [branch.head, branch.fork].into_iter().flatten() {
            check_cut(plan, incomplete_cuts, id, cut)?;
        }
        let mut cursor = branch.head;
        let mut history = None;
        while let Some(Cut(span, at)) = cursor {
            if let Some(position) = public[&span].iter().rev().find(|&&position| position <= at) {
                history = Some(*position);
                break;
            }
            cursor = plan.spans[(span - 1) as usize].parent;
        }
        tx.execute("UPDATE branches SET head_span_id=?2,head_position=?3,history_head=?4,provider_floor=?5 WHERE id=?1",
            params![id.to_string(),branch.head.map(|cut|span_id(cut.0)),branch.head.map(|cut|cut.1),history,floor])?;
    }
    for (&session, &selected) in &plan.selected {
        let last = plan.branches[&selected].head.and_then(|cut| {
            (plan.spans[(cut.0 - 1) as usize].last == cut.1).then(|| match closed[&cut.0] {
                "compact_done" => "done",
                "compact_failed" => "execution_failed",
                "compact_cancelled" => "cancelled",
                result => result,
            })
        });
        let total = serde_json::to_string(&usage.get(&session).copied().unwrap_or_default())?;
        tx.execute(
            "UPDATE sessions SET usage=?2,last_result=?3 WHERE id=?1",
            params![session.to_string(), total, last],
        )?;
    }
    Ok(())
}

fn check_cut(
    plan: &Plan,
    batches: &BTreeMap<i64, Vec<Range<i64>>>,
    branch: BranchId,
    cut: Cut,
) -> Result<()> {
    // The derived input acceptance follows the first visible message. A
    // replay cut at that message alone cannot yet represent old input scope.
    if plan.spans[(cut.0 - 1) as usize].first == cut.1
        || batches
            .get(&cut.0)
            .is_some_and(|ranges| ranges.iter().any(|range| range.contains(&cut.1)))
    {
        return Err(Error::Cut(branch));
    }
    Ok(())
}
