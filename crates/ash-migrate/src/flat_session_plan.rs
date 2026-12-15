//! Frozen v47 history-to-span planner. Compiled with the feasibility tests until
//! the target schema, offline migration and Store ship together.
use super::turn_storage::{images, item_row};
use ash_core::{
    BranchId, Item as SourceItem, ItemBody, ItemId, MessageSource, ProviderBoundary, ProviderData,
    SessionId, Turn, TurnBranch, TurnCursor, TurnHead, TurnId, TurnKind, TurnState,
};
use rusqlite::{Connection, Row};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("not an intact frozen v47 database: {0}")]
    Source(String),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error("invalid history graph at turn {0}")]
    Turn(TurnId),
    #[error("invalid or out-of-session legacy cut: {0:?}")]
    Cut(TurnCursor),
    #[error("legacy provider floor is not visible on branch {0}")]
    ProviderFloor(BranchId),
    #[error("invalid running head for branch {0}")]
    Head(BranchId),
    #[error("invalid migration tree at session {0}")]
    Tree(SessionId),
    #[error("invalid external Bot thread {0}")]
    BotThread(SessionId),
    #[error("invalid selected branch for session {0}")]
    Selection(SessionId),
    #[error("invalid consumed input {item} on turn {turn}")]
    Consumed { turn: TurnId, item: ItemId },
    #[error("invalid unpositioned input on turn {0}")]
    Input(TurnId),
    #[error("invalid v47 image slot {index} on item {item}")]
    Image { item: ItemId, index: i64 },
    #[error("invalid v47 identity: {0}")]
    Identity(String),
    #[error("span or position exceeds SQLite INTEGER")]
    Overflow,
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Cut(pub i64, pub i64);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProviderFloor {
    Fixed(Cut),
    Running { turn: TurnId, through: Option<Cut> },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub id: i64,
    pub owner: BranchId,
    pub first: i64,
    pub last: i64,
    pub parent: Option<Cut>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Placement {
    Positioned { turn: TurnId, cut: Cut },
    Pending { order: i64 },
    Withdrawn { at: String },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Item {
    pub owner: BranchId,
    pub body: ItemBody,
    pub provider: Option<ProviderData>,
    pub placement: Placement,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Branch {
    pub session: SessionId,
    pub head: Option<Cut>,
    pub fork: Option<Cut>,
    pub provider_floor: Option<ProviderFloor>,
    pub next_position: i64,
    pub next_queue: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    pub spans: Vec<Span>,
    pub items: BTreeMap<ItemId, Item>,
    pub agent_reports: BTreeMap<ItemId, super::flat_ingress_import::AgentReport>,
    pub ends: BTreeMap<TurnId, Cut>,
    pub interrupted: BTreeMap<TurnId, Cut>,
    pub accepted: BTreeMap<TurnId, Cut>,
    /// Last supplemental submission in each confirmed inbox run to the reserved
    /// `inputs_received` mark immediately after that run.
    pub received: BTreeMap<ItemId, Cut>,
    pub consumed_through: BTreeMap<TurnId, Cut>,
    pub branches: BTreeMap<BranchId, Branch>,
    pub selected: BTreeMap<SessionId, BranchId>,
    pub excluded_channel_sessions: HashSet<SessionId>,
}

fn rows<T>(
    db: &Connection,
    sql: &str,
    decode: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(db
        .prepare(sql)?
        .query_map([], decode)?
        .collect::<rusqlite::Result<_>>()?)
}

fn id<T: std::str::FromStr + std::fmt::Display>(raw: String) -> Result<T> {
    let parsed: T = raw.parse().map_err(|_| Error::Identity(raw.clone()))?;
    if parsed.to_string() != raw {
        return Err(Error::Identity(raw));
    }
    Ok(parsed)
}

fn index<K: Ord + Copy + std::fmt::Display, V>(
    rows: Vec<V>,
    key: impl Fn(&V) -> K,
) -> Result<BTreeMap<K, V>> {
    let mut indexed = BTreeMap::new();
    for row in rows {
        let id = key(&row);
        if indexed.insert(id, row).is_some() {
            return Err(Error::Identity(id.to_string()));
        }
    }
    Ok(indexed)
}

fn turn_id(cursor: TurnCursor) -> TurnId {
    match cursor {
        TurnCursor::ThroughItem { turn_id, .. } | TurnCursor::EndOfTurn { turn_id } => turn_id,
    }
}

fn parent(turn: &Turn) -> Option<TurnCursor> {
    match turn.state {
        TurnState::Running { parent, .. } | TurnState::Finished { parent, .. } => parent,
        _ => None,
    }
}

// ID ordering only breaks ties between paths. It never establishes parentage.
fn parent_first(turns: &BTreeMap<TurnId, Turn>) -> Result<Vec<TurnId>> {
    let mut ordered = Vec::with_capacity(turns.len());
    let mut done = HashSet::new();
    for &start in turns.keys() {
        let mut seen = HashSet::new();
        let mut chain = Vec::new();
        let mut next = Some(start);
        while let Some(id) = next.filter(|id| !done.contains(id)) {
            if !seen.insert(id) {
                return Err(Error::Turn(id));
            }
            let turn = turns.get(&id).ok_or(Error::Turn(id))?;
            chain.push(id);
            next = parent(turn).map(turn_id);
        }
        for id in chain.into_iter().rev() {
            done.insert(id);
            ordered.push(id);
        }
    }
    Ok(ordered)
}

fn resolve(
    plan: &Plan,
    turns: &BTreeMap<TurnId, Turn>,
    session: SessionId,
    cursor: TurnCursor,
) -> Result<Cut> {
    let turn = turn_id(cursor);
    if !turns.get(&turn).is_some_and(|t| t.session_id == session) {
        return Err(Error::Cut(cursor));
    }
    match cursor {
        TurnCursor::EndOfTurn { .. } => plan.ends.get(&turn).copied(),
        TurnCursor::ThroughItem { item_id, .. } => {
            match plan.items.get(&item_id).map(|i| &i.placement) {
                Some(Placement::Positioned { turn: owner, cut }) if *owner == turn => Some(*cut),
                _ => None,
            }
        }
    }
    .ok_or(Error::Cut(cursor))
}

fn visible_in_span(spans: &[Span], mut head: Option<Cut>, target_span: i64) -> Option<Cut> {
    while let Some(Cut(span, position)) = head {
        if span == target_span {
            return Some(Cut(span, position));
        }
        // Span IDs are contiguous and allocated parent-first by this planner.
        head = spans[(span - 1) as usize].parent;
    }
    None
}

fn next(position: i64) -> Result<i64> {
    position.checked_add(1).ok_or(Error::Overflow)
}

#[expect(
    clippy::too_many_arguments,
    reason = "segment allocation uses the original turn boundaries and the destination branch cursor"
)]
fn allocate_segment(
    plan: &mut Plan,
    owner: BranchId,
    turn: TurnId,
    items: Vec<SourceItem>,
    closed: bool,
    accepted: bool,
    received: &BTreeSet<ItemId>,
    parent: Option<Cut>,
    high: &mut i64,
) -> Result<Option<Cut>> {
    if items.is_empty() && !closed {
        return Ok(parent);
    }
    let id = next(i64::try_from(plan.spans.len()).map_err(|_| Error::Overflow)?)?;
    let first = next((*high).max(parent.map_or(0, |cut| cut.1)))?;
    let accept_after = items
        .iter()
        .skip(1)
        .take_while(|item| {
            matches!(
                item.body,
                ItemBody::Context { .. } | ItemBody::ContextBaseline { .. }
            )
        })
        .count();
    let mut position = first;
    let mut seen_received = BTreeSet::new();
    for (index, item) in items.into_iter().enumerate() {
        plan.items.insert(
            item.id,
            Item {
                owner,
                body: item.body,
                provider: item.provider,
                placement: Placement::Positioned {
                    turn,
                    cut: Cut(id, position),
                },
            },
        );
        position = next(position)?;
        if accepted && index == accept_after {
            plan.accepted.insert(turn, Cut(id, position));
            position = next(position)?;
        }
        if received.contains(&item.id) {
            plan.received.insert(item.id, Cut(id, position));
            seen_received.insert(item.id);
            position = next(position)?;
        }
    }
    if let Some(item) = received.difference(&seen_received).next() {
        return Err(Error::Identity(item.to_string()));
    }
    let last = if closed {
        position
    } else {
        position.checked_sub(1).ok_or(Error::Overflow)?
    };
    next(last)?; // Even the last imported fact must leave a representable append high-water.
    plan.spans.push(Span {
        id,
        owner,
        first,
        last,
        parent,
    });
    let tail = Cut(id, last);
    if closed {
        plan.ends.insert(turn, tail);
    }
    *high = last;
    Ok(Some(tail))
}

fn unpositioned(
    turn: &Turn,
    items: Vec<SourceItem>,
    first: ItemId,
    at: Option<&str>,
    branch: &TurnBranch,
    orders: &mut HashSet<(BranchId, i64)>,
) -> Result<Item> {
    let invalid = || Error::Input(turn.id);
    let [item]: [SourceItem; 1] = items.try_into().map_err(|_| invalid())?;
    let ItemBody::Message {
        submission: Some(submission),
        source,
        ..
    } = &item.body
    else {
        return Err(invalid());
    };
    let order = i64::try_from(submission.queue_order.0).map_err(|_| invalid())?;
    if item.id != first
        || item.position != 0
        || matches!(source, MessageSource::Assistant)
        || submission.original_branch_id != turn.branch_id
        || order <= 0
        || submission.queue_order.0 >= branch.next_queue.0
        || !orders.insert((turn.branch_id, order))
    {
        return Err(invalid());
    }
    let placement = match at {
        Some(at) => Placement::Withdrawn { at: at.to_owned() },
        None => Placement::Pending { order },
    };
    Ok(Item {
        owner: turn.branch_id,
        body: item.body,
        provider: item.provider,
        placement,
    })
}

fn supplemental_inputs(
    turn: &Turn,
    branch: &TurnBranch,
    items: &[SourceItem],
) -> Result<BTreeSet<ItemId>> {
    let runs = submission_runs(items);
    if runs.is_empty() {
        return Ok(BTreeSet::new());
    }
    let invalid = || Error::Input(turn.id);
    let consumed = match &turn.state {
        TurnState::Finished {
            execution: TurnKind::Conversation,
            consumed_through: Some(consumed),
            ..
        }
        | TurnState::Running {
            execution: TurnKind::Conversation,
            consumed_through: Some(consumed),
            ..
        } => consumed,
        _ => return Err(invalid()),
    };
    let first = items.first().ok_or_else(invalid)?;
    if first.position != 0 {
        return Err(invalid());
    }
    validate_submission(first, branch, invalid)?;
    for &(first, last) in &runs {
        if !sealed_boundary(items, first) {
            return Err(invalid());
        }
        for item in &items[first..=last] {
            validate_submission(item, branch, invalid)?;
        }
    }
    for (index, &(_, last)) in runs.iter().enumerate() {
        let next = runs.get(index + 1).map_or(items.len(), |(first, _)| *first);
        validate_supplemental_followers(turn, &items[last + 1..next])?;
    }
    let (_, last) = runs.last().copied().ok_or_else(invalid)?;
    let final_input = items[last].id;
    if *consumed != final_input {
        return Err(Error::Consumed {
            turn: turn.id,
            item: final_input,
        });
    }
    Ok(runs.into_iter().map(|(_, last)| items[last].id).collect())
}

fn submission_runs(items: &[SourceItem]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut first = None;
    for (index, item) in items.iter().enumerate().skip(1) {
        if matches!(
            &item.body,
            ItemBody::Message {
                submission: Some(_),
                ..
            }
        ) {
            first.get_or_insert(index);
        } else if let Some(first) = first.take() {
            runs.push((first, index - 1));
        }
    }
    if let Some(first) = first {
        runs.push((first, items.len() - 1));
    }
    runs
}

fn validate_submission(
    item: &SourceItem,
    branch: &TurnBranch,
    invalid: impl FnOnce() -> Error,
) -> Result<()> {
    if item.provider.is_some() {
        return Err(invalid());
    }
    let ItemBody::Message {
        source,
        submission: Some(submission),
        reply_to: None,
        ..
    } = &item.body
    else {
        return Err(invalid());
    };
    if matches!(source, MessageSource::Assistant)
        || submission.original_branch_id != branch.id
        || submission.queue_order.0 == 0
        || submission.queue_order.0 >= branch.next_queue.0
    {
        return Err(invalid());
    }
    Ok(())
}

fn sealed_boundary(items: &[SourceItem], first: usize) -> bool {
    let mut before = first;
    while before > 0
        && matches!(
            &items[before - 1].body,
            ItemBody::ContinuationReset | ItemBody::Context { .. }
        )
    {
        before -= 1;
    }
    before > 0 && matches!(&items[before - 1].body, ItemBody::ResponseEnd { .. })
}

fn validate_supplemental_followers(turn: &Turn, items: &[SourceItem]) -> Result<()> {
    let mut unsealed_output = false;
    for item in items {
        match &item.body {
            ItemBody::ResponseEnd { .. } => unsealed_output = false,
            ItemBody::ContinuationReset | ItemBody::Context { .. } if !unsealed_output => {}
            ItemBody::Message {
                source: MessageSource::Assistant,
                submission: None,
                ..
            }
            | ItemBody::Reasoning { .. }
            | ItemBody::Tool { .. } => unsealed_output = true,
            _ => return Err(Error::Input(turn.id)),
        }
    }
    if unsealed_output {
        Err(Error::Input(turn.id))
    } else {
        Ok(())
    }
}

#[cfg(test)]
/// Read a stable v47 snapshot. Branch heads and forks are outputs of cut
/// resolution, never inputs to the ancestry or position allocator.
pub(super) fn build(db: &Connection) -> Result<Plan> {
    let snapshot = db.unchecked_transaction()?;
    let plan = build_snapshot(&snapshot)?;
    snapshot.commit()?;
    Ok(plan)
}

/// Validate the actual parent chains before using the persisted root to apply scope.
fn channel_sessions(db: &Connection) -> Result<HashSet<SessionId>> {
    let sessions = rows(db, "SELECT id,root_id FROM sessions", |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let reachable: HashSet<_> = rows(
        db,
        "WITH RECURSIVE tree(id,root) AS (
            SELECT id,id FROM sessions WHERE parent_id IS NULL
            UNION ALL
            SELECT s.id,t.root FROM tree t JOIN sessions s
            ON s.parent_id=t.id AND s.root_id=t.root
         ) SELECT id FROM tree",
        |r| r.get::<_, String>(0),
    )?
    .into_iter()
    .collect();
    let threads = rows(db, "SELECT session_id,owner_id FROM bot_threads", |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let thread_ids: HashSet<_> = threads.iter().map(|(thread, _)| thread.as_str()).collect();
    let roots: HashSet<_> = sessions
        .iter()
        .filter(|(session, root)| session == root)
        .map(|(session, _)| session.as_str())
        .collect();
    for (thread, owner) in &threads {
        if !roots.contains(thread.as_str())
            || !roots.contains(owner.as_str())
            || thread_ids.contains(owner.as_str())
        {
            return Err(Error::BotThread(id(thread.clone())?));
        }
    }
    let mut excluded = HashSet::new();
    for (session, root) in &sessions {
        if !reachable.contains(session) {
            return Err(Error::Tree(id(session.clone())?));
        }
        if thread_ids.contains(root.as_str()) {
            excluded.insert(id(session.clone())?);
        }
    }
    Ok(excluded)
}

pub(super) fn build_snapshot(db: &Connection) -> Result<Plan> {
    super::to_v47::verify_layout(db).map_err(|e| Error::Source(e.to_string()))?;
    super::database::validate_integrity(db).map_err(|e| Error::Source(e.to_string()))?;
    let excluded_channel_sessions = channel_sessions(db)?;
    let turns = index(
        rows(db, "SELECT * FROM turns", super::turn_storage::turn_row)?
            .into_iter()
            .filter(|t| !excluded_channel_sessions.contains(&t.session_id))
            .collect(),
        |t| t.id,
    )?;
    let branches = index(
        rows(
            db,
            "SELECT * FROM branches",
            super::turn_storage::branch_row,
        )?
        .into_iter()
        .filter(|b| !excluded_channel_sessions.contains(&b.session_id))
        .collect(),
        |b| b.id,
    )?;
    let mut by_turn: BTreeMap<TurnId, Vec<SourceItem>> = BTreeMap::new();
    for item in rows(
        db,
        "SELECT i.* FROM items i JOIN sessions s ON s.id=i.session_id
         WHERE NOT EXISTS (SELECT 1 FROM bot_threads t WHERE t.session_id=s.root_id)
         ORDER BY i.turn_id,i.position",
        item_row,
    )? {
        by_turn.entry(item.turn_id).or_default().push(item);
    }
    let mut plan = Plan {
        excluded_channel_sessions,
        ..Plan::default()
    };
    let mut high = BTreeMap::new();
    let mut tails = BTreeMap::new();
    let mut orders = HashSet::new();
    for turn in parent_first(&turns)? {
        let source = &turns[&turn];
        let owner = source.branch_id;
        let branch = branches
            .get(&owner)
            .filter(|b| b.session_id == source.session_id)
            .ok_or(Error::Turn(turn))?;
        let items = by_turn.remove(&turn).unwrap_or_default();
        let ingress = match &source.state {
            TurnState::Pending { first_item } => Some((*first_item, None)),
            TurnState::Withdrawn { first_item, at } => Some((*first_item, Some(at.as_str()))),
            _ => None,
        };
        if let Some((first, at)) = ingress {
            plan.items.insert(
                first,
                unpositioned(source, items, first, at, branch, &mut orders)?,
            );
            continue;
        }
        let parent = parent(source)
            .map(|cursor| resolve(&plan, &turns, source.session_id, cursor))
            .transpose()?;
        let consumed = match source.state {
            TurnState::Running {
                consumed_through, ..
            }
            | TurnState::Finished {
                consumed_through, ..
            } => consumed_through,
            TurnState::Pending { .. } | TurnState::Withdrawn { .. } => None,
        };
        let accepted = consumed.is_some() && !items.is_empty();
        let received = supplemental_inputs(source, branch, &items)?;
        let tail = allocate_segment(
            &mut plan,
            owner,
            turn,
            items,
            matches!(source.state, TurnState::Finished { .. }),
            accepted,
            &received,
            parent,
            high.entry(owner).or_insert(0),
        )?;
        if let Some(item) = consumed {
            let Some(Item {
                body:
                    ItemBody::Message {
                        submission: Some(_),
                        source,
                        ..
                    },
                placement:
                    Placement::Positioned {
                        turn: item_turn,
                        cut,
                    },
                ..
            }) = plan.items.get(&item)
            else {
                return Err(Error::Consumed { turn, item });
            };
            if *item_turn != turn || matches!(source, MessageSource::Assistant) {
                return Err(Error::Consumed { turn, item });
            }
            if let Some(mark) = plan.received.get(&item) {
                if *mark != Cut(cut.0, next(cut.1)?) {
                    return Err(Error::Consumed { turn, item });
                }
            }
            plan.consumed_through.insert(turn, *cut);
        }
        tails.insert(turn, tail);
    }
    if let Some((&turn, _)) = by_turn.first_key_value() {
        return Err(Error::Turn(turn));
    }
    restore_images(db, &mut plan)?;
    for (owner, branch) in branches {
        let session = branch.session_id;
        let fixed = |cursor| resolve(&plan, &turns, session, cursor);
        let head = match branch.head {
            Some(TurnHead::Fixed { cursor }) => Some(fixed(cursor)?),
            Some(TurnHead::Running { turn_id }) => {
                if !turns.get(&turn_id).is_some_and(|t| {
                    t.branch_id == owner
                        && t.session_id == session
                        && matches!(t.state, TurnState::Running { .. })
                }) {
                    return Err(Error::Head(owner));
                }
                tails[&turn_id]
            }
            None => None,
        };
        let fork = branch.fork.map(fixed).transpose()?;
        let visible_cut = |cut: Cut| {
            visible_in_span(&plan.spans, head, cut.0)
                .map(|Cut(span, position)| Cut(span, position.min(cut.1)))
        };
        let provider_floor = branch
            .provider_floor
            .map(|boundary| {
                let invalid = || Error::ProviderFloor(owner);
                match boundary {
                    ProviderBoundary::ThroughTurn { turn_id }
                        if branch.head == Some(TurnHead::Running { turn_id }) =>
                    {
                        Ok(ProviderFloor::Running {
                            turn: turn_id,
                            through: head,
                        })
                    }
                    ProviderBoundary::ThroughTurn { turn_id } => {
                        let end =
                            fixed(TurnCursor::EndOfTurn { turn_id }).map_err(|_| invalid())?;
                        // A branch may inherit only a prefix of the floor's original execution.
                        Ok(ProviderFloor::Fixed(visible_cut(end).ok_or_else(invalid)?))
                    }
                    ProviderBoundary::ThroughItem { turn_id, item_id } => {
                        let cut = fixed(TurnCursor::ThroughItem { turn_id, item_id })
                            .map_err(|_| invalid())?;
                        if visible_cut(cut) != Some(cut) {
                            return Err(invalid());
                        }
                        Ok(ProviderFloor::Fixed(cut))
                    }
                }
            })
            .transpose()?;
        let next_position = next(
            high.get(&owner)
                .copied()
                .unwrap_or(0)
                .max(head.map_or(0, |cut| cut.1)),
        )?;
        plan.branches.insert(
            owner,
            Branch {
                session,
                head,
                fork,
                provider_floor,
                next_position,
                next_queue: i64::try_from(branch.next_queue.0).map_err(|_| Error::Overflow)?,
            },
        );
    }
    for (session, selected) in rows(db, "SELECT id,selected_branch_id FROM sessions", |r| {
        Ok((r.get(0)?, r.get(1)?))
    })? {
        let session = id(session)?;
        if plan.excluded_channel_sessions.contains(&session) {
            continue;
        }
        let selected = id(selected)?;
        if !plan
            .branches
            .get(&selected)
            .is_some_and(|b| b.session == session)
        {
            return Err(Error::Selection(session));
        }
        plan.selected.insert(session, selected);
    }
    Ok(plan)
}

/// Reserve a target-only interruption, leaving all source cursor mappings unchanged.
pub(super) fn plan_interruptions(source: &Connection, plan: &mut Plan) -> Result<()> {
    let mut stmt = source.prepare(
        "SELECT t.id,t.session_id,t.branch_id,
            (s.parent_id IS NULL AND s.root_id=s.id OR EXISTS(
                SELECT 1 FROM agent_creations a
                WHERE a.session_id=s.id
                  AND a.source_session=s.parent_id AND a.source_session=s.root_id
            )) AND s.selected_branch_id=b.id AND b.head_kind='running' AND b.head_turn_id=t.id
         FROM turns t JOIN sessions s ON s.id=t.session_id JOIN branches b ON b.id=t.branch_id
         WHERE t.state_kind='running'",
    )?;
    let source_spans: BTreeMap<_, _> = plan
        .items
        .values()
        .filter_map(|item| match item.placement {
            Placement::Positioned { turn, cut } => Some((turn, cut.0)),
            _ => None,
        })
        .collect();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let session: SessionId = id(row.get(1)?)?;
        if plan.excluded_channel_sessions.contains(&session) {
            continue;
        }
        let turn: TurnId = id(row.get(0)?)?;
        let owner: BranchId = id(row.get(2)?)?;
        if !row.get::<_, Option<bool>>(3)?.unwrap_or(false) {
            return Err(Error::Head(owner));
        }
        let id = *source_spans.get(&turn).ok_or(Error::Turn(turn))?;
        let span = &mut plan.spans[(id - 1) as usize];
        let branch = plan.branches.get_mut(&owner).ok_or(Error::Head(owner))?;
        if branch.head != Some(Cut(id, span.last)) || branch.next_position != next(span.last)? {
            return Err(Error::Head(owner));
        }
        span.last = next(branch.next_position)?; // public interruption, then private closure
        branch.next_position = next(span.last)?;
        let closure = Cut(id, span.last);
        branch.head = Some(closure);
        plan.interrupted.insert(turn, closure);
    }
    Ok(())
}

fn restore_images(db: &Connection, plan: &mut Plan) -> Result<()> {
    let mut statement = db.prepare(
        "SELECT a.item_id,a.content_index,a.data FROM item_images a
         JOIN items i ON i.id=a.item_id JOIN sessions s ON s.id=i.session_id
         WHERE NOT EXISTS (SELECT 1 FROM bot_threads t WHERE t.session_id=s.root_id)",
    )?;
    let mut rows = statement.query([])?;
    let mut blobs = BTreeMap::new();
    while let Some(row) = rows.next()? {
        blobs.insert((id(row.get(0)?)?, row.get(1)?), row.get::<_, Vec<u8>>(2)?);
    }
    for (&item, entry) in &mut plan.items {
        for (index, data) in images(&mut entry.body) {
            let index = i64::try_from(index).map_err(|_| Error::Overflow)?;
            if !data.is_empty() {
                return Err(Error::Image { item, index });
            }
            *data = blobs
                .remove(&(item, index))
                .ok_or(Error::Image { item, index })?
                .into();
        }
    }
    if let Some((&(item, index), _)) = blobs.first_key_value() {
        return Err(Error::Image { item, index });
    }
    Ok(())
}

#[test]
fn flat_session_planner_rejects_exhausted_append_position() {
    let mut plan = Plan::default();
    assert!(matches!(
        allocate_segment(
            &mut plan,
            BranchId::new(),
            TurnId::new(),
            vec![],
            true,
            false,
            &BTreeSet::new(),
            None,
            &mut (i64::MAX - 1)
        ),
        Err(Error::Overflow)
    ));
    assert!(plan.spans.is_empty());
}

#[test]
fn frozen_v47_scope_keeps_main_bot_and_excludes_the_external_thread_tree() {
    use ash_core::{
        Content, InputMode, MessageContent, QueueOrder, Submission, ToolCallId, ToolOutput,
        ToolProgress,
    };
    let mut db = Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    crate::initialize_schema(&tx).unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES('project','/fixture')",
        [],
    )
    .unwrap();
    let content = vec![
        MessageContent::Text {
            text: "fixture".into(),
        },
        MessageContent::Image {
            media_type: "image/png".into(),
            data: Default::default(),
            alt: None,
        },
        MessageContent::Image {
            media_type: "image/jpeg".into(),
            data: Default::default(),
            alt: Some("second".into()),
        },
    ];
    let body = ItemBody::Message {
        source: MessageSource::Assistant,
        content,
        submission: None,
        reply_to: None,
    };
    let raw = serde_json::to_string(&body).unwrap();
    let provider = ProviderData {
        tools_hash: Some("original".into()),
        route: "fixture/model".into(),
        protocol: "fixture".into(),
        model: "model".into(),
        data: serde_json::json!({"private":5}),
    };
    let private = serde_json::to_string(&provider).unwrap();
    let session = |parent: Option<(SessionId, SessionId)>, has_images: bool| {
        let id = SessionId::new();
        let branch = BranchId::new();
        let turn = TurnId::new();
        let item = ItemId::new();
        let root = parent.map_or(id, |(_, root)| root);
        tx.execute(
            "INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at)
             VALUES(?1,'project',?2,?3,?4,'same name','{}','now','now')",
            rusqlite::params![id.to_string(), parent.map(|(parent, _)| parent.to_string()), root.to_string(), branch.to_string()],
        ).unwrap();
        let head = TurnHead::Fixed {
            cursor: TurnCursor::EndOfTurn { turn_id: turn },
        };
        tx.execute(
            "INSERT INTO branches(id,session_id,head,request,next_queue) VALUES(?1,?2,?3,'null',2)",
            rusqlite::params![
                branch.to_string(),
                id.to_string(),
                serde_json::to_string(&head).unwrap()
            ],
        )
        .unwrap();
        let state = TurnState::Finished {
            execution: ash_core::TurnKind::Conversation,
            parent: None,
            started_at: "now".into(),
            finished_at: "now".into(),
            result: ash_core::TurnResult::Interrupted,
            usage: ash_core::Usage::default(),
            consumed_through: parent.map(|_| item),
        };
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,'now',?4)",
            rusqlite::params![
                turn.to_string(),
                id.to_string(),
                branch.to_string(),
                serde_json::to_string(&state).unwrap()
            ],
        )
        .unwrap();
        let text_body = ItemBody::Message {
            source: if parent.is_some() {
                MessageSource::User
            } else {
                MessageSource::Assistant
            },
            content: vec![MessageContent::Text {
                text: "fixture".into(),
            }],
            submission: parent.map(|_| Submission {
                original_branch_id: branch,
                original_mode: InputMode::Followup,
                queue_order: QueueOrder(1),
                created_at: "now".into(),
            }),
            reply_to: None,
        };
        tx.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body,provider) VALUES(?1,?2,?3,0,?4,?5)",
            rusqlite::params![
                item.to_string(),
                id.to_string(),
                turn.to_string(),
                if has_images { raw.clone() } else { serde_json::to_string(&text_body).unwrap() },
                has_images.then_some(&private),
            ],
        )
        .unwrap();
        (id, branch, turn, item)
    };
    let ordinary = session(None, true);
    let main_bot = session(None, false);
    let main_child = session(Some((main_bot.0, main_bot.0)), false);
    let channel = session(None, true);
    let channel_child = session(Some((channel.0, channel.0)), false);
    let channel_grandchild = session(Some((channel_child.0, channel.0)), false);
    for bot in [main_bot.0, channel.0] {
        tx.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,'{}')",
            [bot.to_string()],
        )
        .unwrap();
    }
    tx.execute(
        "INSERT INTO bot_threads(session_id,owner_id) VALUES(?1,?2)",
        rusqlite::params![channel.0.to_string(), main_bot.0.to_string()],
    )
    .unwrap();
    for (branch, floor) in [
        (
            ordinary.1,
            ProviderBoundary::ThroughTurn {
                turn_id: ordinary.2,
            },
        ),
        (
            main_child.1,
            ProviderBoundary::ThroughItem {
                turn_id: main_child.2,
                item_id: main_child.3,
            },
        ),
    ] {
        tx.execute(
            "UPDATE branches SET provider_floor=?1 WHERE id=?2",
            rusqlite::params![serde_json::to_string(&floor).unwrap(), branch.to_string()],
        )
        .unwrap();
    }
    let tool = ItemId::new();
    tx.execute(
        "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,1,?4)",
        rusqlite::params![
            tool.to_string(),
            main_bot.0.to_string(),
            main_bot.2.to_string(),
            serde_json::to_string(&ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "fixture".into(),
                preview: Default::default(),
                progress: ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Ok(ToolOutput {
                        attachments: vec![
                            Content::Text("text".into()),
                            Content::Image {
                                media_type: "image/png".into(),
                                data: Default::default()
                            }
                        ],
                        ..ToolOutput::default()
                    })
                },
            })
            .unwrap()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO item_images VALUES(?1,1,X'ABCD')",
        [tool.to_string()],
    )
    .unwrap();
    tx.commit().unwrap();

    for (index, bytes) in [(1, [0u8, 128, 255]), (2, [2, 3, 4])] {
        db.execute(
            "INSERT INTO item_images VALUES(?1,?2,?3)",
            rusqlite::params![ordinary.3.to_string(), index, bytes.as_slice()],
        )
        .unwrap();
    }
    // The channel's payload is outside the plan; missing channel image slots do not affect retained facts.
    let plan = build(&db).unwrap();
    let item = &plan.items[&ordinary.3];
    let ItemBody::Message { content, .. } = &item.body else {
        panic!("expected the original message")
    };
    assert!(
        matches!(&content[1], MessageContent::Image { data, .. } if data.as_ref() == [0, 128, 255])
    );
    assert!(
        matches!(&content[2], MessageContent::Image { data, alt, .. } if data.as_ref() == [2,3,4] && alt.as_deref() == Some("second"))
    );
    assert_eq!(item.provider.as_ref(), Some(&provider));
    assert!(matches!(&plan.items[&tool].body,
        ItemBody::Tool { progress: ToolProgress::Finished { result: Ok(result), .. }, .. }
        if matches!(&result.attachments[1], Content::Image { data, .. } if data.as_ref() == [0xab, 0xcd])));
    assert_eq!(
        plan.excluded_channel_sessions,
        HashSet::from([channel.0, channel_child.0, channel_grandchild.0])
    );
    let Placement::Positioned { cut, .. } = plan.items[&main_child.3].placement else {
        panic!("expected positioned input");
    };
    assert_eq!(plan.consumed_through, BTreeMap::from([(main_child.2, cut)]));
    assert_ne!(cut, plan.ends[&main_child.2]);
    assert_eq!(
        plan.branches[&ordinary.1].provider_floor,
        Some(ProviderFloor::Fixed(plan.ends[&ordinary.2]))
    );
    assert_eq!(
        plan.branches[&main_child.1].provider_floor,
        Some(ProviderFloor::Fixed(cut))
    );
    let retained = [ordinary, main_bot, main_child];
    assert_eq!(
        plan.selected,
        retained.map(|(id, branch, _, _)| (id, branch)).into()
    );
    assert_eq!(
        plan.branches.keys().copied().collect::<HashSet<_>>(),
        HashSet::from(retained.map(|(_, branch, _, _)| branch))
    );
    assert_eq!(
        plan.items.keys().copied().collect::<HashSet<_>>(),
        retained
            .into_iter()
            .map(|(_, _, _, item)| item)
            .chain([tool])
            .collect()
    );
    assert_eq!(
        plan.ends.keys().copied().collect::<HashSet<_>>(),
        HashSet::from(retained.map(|(_, _, turn, _)| turn))
    );

    db.execute(
        "INSERT INTO item_images VALUES(?1,0,?2)",
        rusqlite::params![ordinary.3.to_string(), [42u8].as_slice()],
    )
    .unwrap();
    assert!(matches!(build(&db), Err(Error::Image { item, index: 0 }) if item == ordinary.3));

    // Both parent and root remain real, foreign-key-valid sessions. The inconsistent
    // chain must not make a retained child silently look like a channel descendant.
    db.execute(
        "UPDATE sessions SET root_id=?1 WHERE id=?2",
        rusqlite::params![channel.0.to_string(), main_child.0.to_string()],
    )
    .unwrap();
    assert!(matches!(build(&db), Err(Error::Tree(session)) if session == main_child.0));
}

#[cfg(test)]
mod supplemental_tests {
    use super::*;
    use ash_core::{
        BudgetCheckpoint, InputMode, MessageContent, QueueOrder, RequestScope, Submission,
        TurnKind, TurnResult, Usage,
    };

    struct Fixture {
        session: SessionId,
        turn: TurnId,
        branch: TurnBranch,
        items: Vec<SourceItem>,
    }

    impl Fixture {
        fn new(branch: BranchId, bodies: Vec<ItemBody>) -> Self {
            let session = SessionId::new();
            let turn = TurnId::new();
            let items = bodies
                .into_iter()
                .enumerate()
                .map(|(position, body)| SourceItem {
                    id: ItemId::new(),
                    session_id: session,
                    turn_id: turn,
                    position: position as u64,
                    body,
                    provider: None,
                })
                .collect();
            Self {
                session,
                turn,
                branch: TurnBranch {
                    id: branch,
                    session_id: session,
                    fork: None,
                    head: None,
                    request: serde_json::Value::Null,
                    provider_floor: None,
                    next_queue: QueueOrder(10),
                },
                items,
            }
        }

        fn finished(&self, consumed: ItemId) -> Turn {
            Turn {
                id: self.turn,
                session_id: self.session,
                branch_id: self.branch.id,
                created_at: "2026-01-01".into(),
                state: TurnState::Finished {
                    execution: TurnKind::Conversation,
                    parent: None,
                    started_at: "2026-01-01".into(),
                    finished_at: "2026-01-01".into(),
                    result: TurnResult::Interrupted,
                    usage: Usage::default(),
                    consumed_through: Some(consumed),
                },
            }
        }
    }

    fn submission(branch: BranchId, order: u64) -> ItemBody {
        ItemBody::Message {
            source: MessageSource::User,
            content: vec![MessageContent::Text {
                text: format!("input {order}"),
            }],
            submission: Some(Submission {
                original_branch_id: branch,
                original_mode: InputMode::Steer,
                queue_order: QueueOrder(order),
                created_at: "2026-01-01".into(),
            }),
            reply_to: None,
        }
    }

    fn assistant(text: &str) -> ItemBody {
        ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text { text: text.into() }],
            submission: None,
            reply_to: None,
        }
    }

    fn response() -> ItemBody {
        ItemBody::ResponseEnd { budget: None }
    }

    fn response_with_budget() -> ItemBody {
        ItemBody::ResponseEnd {
            budget: Some(BudgetCheckpoint {
                version: 1,
                scope: RequestScope {
                    identity: "fixture".into(),
                    prefix_len: 1,
                    prefix_hash: "hash".into(),
                },
                estimated_input: 2,
                observed_input: 3,
            }),
        }
    }

    #[test]
    fn plans_each_maximal_supplemental_run_and_reserves_its_mark() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![
                submission(branch, 1),
                assistant("first"),
                response_with_budget(),
                submission(branch, 3),
                submission(branch, 2),
                ItemBody::ContinuationReset,
                assistant("second"),
                response(),
                submission(branch, 4),
                submission(branch, 5),
            ],
        );
        let turn = fixture.finished(fixture.items[9].id);

        let received = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap();

        assert_eq!(
            received,
            BTreeSet::from([fixture.items[4].id, fixture.items[9].id])
        );
        let mut plan = Plan::default();
        let mut high = 0;
        allocate_segment(
            &mut plan,
            branch,
            turn.id,
            fixture.items.clone(),
            true,
            true,
            &received,
            None,
            &mut high,
        )
        .unwrap();
        let cut = |id| match plan.items[&id].placement {
            Placement::Positioned { cut, .. } => cut,
            _ => panic!("expected positioned Item"),
        };
        assert_eq!(plan.accepted[&turn.id].1, cut(fixture.items[0].id).1 + 1);
        assert_eq!(
            plan.received[&fixture.items[4].id].1,
            cut(fixture.items[4].id).1 + 1
        );
        assert_eq!(
            plan.received[&fixture.items[9].id].1,
            cut(fixture.items[9].id).1 + 1
        );
        assert_eq!(
            plan.ends[&turn.id].1,
            plan.received[&fixture.items[9].id].1 + 1
        );
        assert!(cut(fixture.items[3].id).1 < cut(fixture.items[4].id).1);
    }

    #[test]
    fn accepts_a_run_after_a_response_followed_by_reset() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![
                submission(branch, 1),
                response(),
                ItemBody::ContinuationReset,
                submission(branch, 2),
            ],
        );
        let turn = fixture.finished(fixture.items[3].id);

        let received = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap();

        assert_eq!(received, BTreeSet::from([fixture.items[3].id]));
    }

    #[test]
    fn leaves_received_empty_without_a_supplemental_run() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![submission(branch, 1), assistant("answer"), response()],
        );
        let turn = fixture.finished(fixture.items[0].id);

        let received = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap();

        assert!(received.is_empty());
    }

    #[test]
    fn rejects_submissions_before_a_sealed_response() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![submission(branch, 1), submission(branch, 2), response()],
        );
        let turn = fixture.finished(fixture.items[1].id);

        let error = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap_err();

        assert!(matches!(error, Error::Input(turn) if turn == fixture.turn));
    }

    #[test]
    fn rejects_output_after_a_run_unless_a_later_response_seals_it() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![
                submission(branch, 1),
                response(),
                submission(branch, 2),
                assistant("unsealed"),
            ],
        );
        let turn = fixture.finished(fixture.items[2].id);

        let error = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap_err();

        assert!(matches!(error, Error::Input(turn) if turn == fixture.turn));
    }

    #[test]
    fn rejects_a_second_run_without_an_intervening_sealed_response() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![
                submission(branch, 1),
                response(),
                submission(branch, 2),
                assistant("unsealed"),
                submission(branch, 3),
            ],
        );
        let turn = fixture.finished(fixture.items[4].id);

        let error = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap_err();

        assert!(matches!(error, Error::Input(turn) if turn == fixture.turn));
    }

    #[test]
    fn rejects_final_consumption_that_does_not_name_the_last_supplement() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![submission(branch, 1), response(), submission(branch, 2)],
        );
        let turn = fixture.finished(fixture.items[0].id);

        let error = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap_err();

        assert!(matches!(
            error,
            Error::Consumed { turn, item } if turn == fixture.turn && item == fixture.items[2].id
        ));
    }

    #[test]
    fn rejects_supplemental_submissions_outside_the_source_branch_scope() {
        let branch = BranchId::new();
        let fixture = Fixture::new(
            branch,
            vec![
                submission(branch, 1),
                response(),
                submission(BranchId::new(), 2),
            ],
        );
        let turn = fixture.finished(fixture.items[2].id);

        let error = supplemental_inputs(&turn, &fixture.branch, &fixture.items).unwrap_err();

        assert!(matches!(error, Error::Input(turn) if turn == fixture.turn));
    }
}
