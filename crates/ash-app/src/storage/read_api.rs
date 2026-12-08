//! App reads share the bounded target queries; complete facts are explicit Rust-only exports.
use super::*;
use ash_core::{
    Content, Item, ItemBody, ItemId, MessageContent, ToolProgress, Turn, TurnBranch, TurnCursor,
    TurnId, TurnResult, TurnState,
};
use std::{collections::HashSet, sync::Arc};

type HistoryPreview = (TurnId, bool, ash_core::Usage, Option<crate::ItemOverview>);

pub(crate) fn capture_history_preview(
    active: &parking_lot::RwLock<crate::active_parts::LiveParts>,
    session: SessionId,
) -> Option<HistoryPreview> {
    let live = active
        .read()
        .get(&session)
        .map(|(turn, parts)| (*turn, parts.clone()));
    let live = live.map(|(turn, parts)| {
        let parts = parts.lock();
        let tail = parts.parts.iter().rev().find(|part| {
            !part.body.is_internal() && !matches!(part.body, ash_core::PartBody::Received { .. })
        });
        let item = tail.and_then(|part| parts.view(part, turn));
        (turn, parts.has_output(), parts.usage, item)
    });
    live
}

pub(crate) fn overlay_history_preview(
    page: &mut crate::TurnHistoryPage,
    live: Option<HistoryPreview>,
    durable_tail: bool,
) {
    if let Some((turn, has_output, live_usage, item)) = live {
        if let Some(view) = page.turns.iter_mut().find(|view| {
            view.id == turn
                && matches!(view.state, TurnState::Running { .. })
                && !view
                    .stats
                    .as_ref()
                    .is_some_and(|stats| stats.coverage == crate::StatsCoverage::Loaded)
        }) {
            let view = Arc::make_mut(view);
            view.has_output |= has_output;
            if let TurnState::Running { usage, .. } = &mut view.state {
                usage.input_tokens = usage.input_tokens.max(live_usage.input_tokens);
                usage.output_tokens = usage.output_tokens.max(live_usage.output_tokens);
                usage.generation_ms = usage.generation_ms.max(live_usage.generation_ms);
            }
            if let Some(item) = item.filter(|live| {
                !durable_tail
                    && !page.items.iter().any(|confirmed| {
                        confirmed.turn_id == turn && confirmed.position >= live.position
                    })
            }) {
                page.range.messages_complete = false;
                page.items.retain(|item| {
                    item.turn_id != turn
                        || (item.position == 0
                            && matches!(
                                &item.body,
                                crate::ItemPreview::Message {
                                    submission: Some(_),
                                    ..
                                }
                            ))
                });
                if matches!(item.body, crate::ItemPreview::Message { .. }) {
                    page.items.push(item);
                }
            }
        }
    }
}

pub(crate) fn check_detail_size(detail: &crate::ItemDetail) -> Result<()> {
    let mut bytes = ash_core::ByteCount(0);
    serde_json::to_writer(&mut bytes, detail).map_err(db)?;
    if bytes.0 > crate::DETAIL_BYTES {
        return Err(AppError::ItemTooLarge { item_id: detail.id }.into());
    }
    Ok(())
}
fn visible(c: &Connection, session: SessionId, turn: TurnId) -> Result<Option<u64>> {
    visible_in(c, &get_session(c, session)?, turn)
}

fn visible_in(c: &Connection, owner: &Session, turn: TurnId) -> Result<Option<u64>> {
    let turn_record = transactions::get_turn(c, turn)?;
    visible_turn(c, owner, &turn_record)
}

fn visible_turn(c: &Connection, owner: &Session, turn: &Turn) -> Result<Option<u64>> {
    if turn.session_id != owner.id {
        return Err(AppError::Forbidden.into());
    }
    if matches!(
        turn.state,
        TurnState::Pending { .. } | TurnState::Withdrawn { .. }
    ) && turn.branch_id == owner.selected_branch_id
    {
        return Ok(Some(0));
    }
    turn_reads::visible_limit(c, owner.selected_branch_id, turn.id)
}

fn selected_owner(
    c: &Connection,
    observed: SessionId,
    session: SessionId,
    branch: BranchId,
) -> Result<Session> {
    let owner = get_session(c, session)?;
    if observed != session && get_session(c, observed)?.root_id != owner.root_id {
        return Err(AppError::Forbidden.into());
    }
    if owner.selected_branch_id != branch {
        return Err(AppError::Conflict.into());
    }
    Ok(owner)
}

#[derive(Clone, Copy)]
struct ProcessTarget {
    observed: SessionId,
    session: SessionId,
    branch: BranchId,
    turn: TurnId,
}

struct ProcessRead<'a> {
    db: &'a Connection,
    target: ProcessTarget,
    last: Option<u64>,
    facts: &'a [super::timeline::Fact],
    parts: Option<&'a crate::active_parts::SharedParts>,
}

impl ProcessRead<'_> {
    fn items(
        &self,
        slots: Vec<turn_reads::SelectedItem>,
    ) -> Result<Option<Vec<crate::ItemOverview>>> {
        use turn_reads::SelectedItem;
        let wanted = slots
            .iter()
            .filter_map(|slot| match slot {
                SelectedItem::Stored(_) => None,
                SelectedItem::Temporary(cursor) => Some(cursor.item_id),
            })
            .collect::<HashSet<_>>();
        let mut views = std::collections::HashMap::new();
        if !wanted.is_empty() {
            let parts = self.parts.ok_or(AppError::Conflict)?;
            views.extend(
                parts
                    .lock()
                    .views_for(self.target.turn, &wanted)
                    .into_iter()
                    .map(|item| (item.id, item)),
            );
            if slots.iter().any(|slot| matches!(slot,
                SelectedItem::Temporary(cursor) if views.get(&cursor.item_id).is_none_or(|item| item.position != cursor.position)
            )) {
                // A confirmation or revocation overtook the SQLite snapshot.
                return Ok(None);
            }
        }
        turn_reads::materialize_items(slots, |cursor| views.remove(&cursor.item_id)).map(Some)
    }

    fn timeline(self, position: &crate::ItemPosition) -> Result<Option<crate::TimelinePage>> {
        use super::timeline::SelectedRow;
        let (workspace, root) = super::workspaces::stats_workspace(self.db, self.target.session)?;
        let page = super::timeline::select_page(
            self.db,
            self.target.session,
            self.target.turn,
            position.clone(),
            self.last,
            self.facts,
            (workspace, &root),
        )?;
        let mut slots = Vec::new();
        let groups = page
            .rows
            .into_iter()
            .map(|row| match row {
                SelectedRow::Item(slot) => {
                    slots.push(slot);
                    None
                }
                SelectedRow::Group {
                    start,
                    end,
                    item_count,
                    stats,
                    active,
                    tool_preview,
                    failed,
                } => Some(crate::TimelineRow::Group {
                    start,
                    end,
                    item_count,
                    stats,
                    active,
                    tool_preview,
                    failed,
                }),
            })
            .collect::<Vec<_>>();
        let Some(items) = self.items(slots)? else {
            return Ok(None);
        };
        let mut items = items.into_iter();
        let rows = groups
            .into_iter()
            .map(|group| match group {
                Some(row) => Ok(row),
                None => Ok(crate::TimelineRow::Item {
                    item: items.next().ok_or(AppError::Conflict)?,
                }),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(crate::TimelinePage {
            range: page.range,
            rows,
        }))
    }

    fn group(
        self,
        group: &crate::ItemGroup,
        position: &crate::ItemPosition,
    ) -> Result<Option<crate::ItemPage>> {
        let page = super::timeline::select_group_items(
            self.db,
            self.target.session,
            self.target.turn,
            position.clone(),
            group.clone(),
            self.last,
            self.facts,
        )?;
        Ok(self.items(page.items)?.map(|items| crate::ItemPage {
            range: page.range,
            items,
        }))
    }
}

fn stored_item_position(
    c: &Connection,
    session: SessionId,
    item: ItemId,
) -> Result<Option<(TurnId, u64)>> {
    c.query_row(
        "SELECT turn_id,position FROM items WHERE id=?1 AND session_id=?2",
        params![item.to_string(), session.to_string()],
        |row| Ok((id(row, "turn_id")?, natural(row, "position")?)),
    )
    .optional()
    .map_err(db)
}

fn require_visible_item(c: &Connection, session: SessionId, item: ItemId) -> Result<()> {
    let (turn, position) = stored_item_position(c, session, item)?.ok_or(AppError::NotFound)?;
    if visible(c, session, turn)?.is_some_and(|last| position > last) {
        return Err(AppError::NotFound.into());
    }
    Ok(())
}

impl Store {
    pub async fn debug_turns(
        &self,
        session: SessionId,
        branch: Option<BranchId>,
        before: Option<TurnId>,
    ) -> Result<crate::DebugTurnPage> {
        self.read(move |c| debug_reads::history(c, session, branch, before))
            .await
    }
    pub async fn debug_items(
        &self,
        session: SessionId,
        branch: Option<BranchId>,
        turn: TurnId,
        position: crate::ItemPosition,
    ) -> Result<crate::ItemPage> {
        self.read(move |c| debug_reads::items(c, session, branch, turn, position))
            .await
    }
    pub async fn debug_item_detail(
        &self,
        session: SessionId,
        branch: Option<BranchId>,
        item: ItemId,
    ) -> Result<crate::ItemDetail> {
        self.read(move |c| debug_reads::detail(c, session, branch, item))
            .await
    }

    pub async fn export_history(&self, session: SessionId) -> Result<Vec<(Turn, Vec<Item>)>> {
        self.read(move |c| {
            let branch = get_session(c, session)?.selected_branch_id;
            transactions::history(c, &transactions::get_branch(c, branch)?, None)
        })
        .await
    }

    pub async fn history_page(
        &self,
        session: SessionId,
        branch: BranchId,
        position: crate::HistoryPosition,
        limit: crate::HistoryLimit,
    ) -> Result<crate::TurnHistoryPage> {
        let active = self.active_parts.clone();
        self.read(move |c| {
            // Capture the live preview before reading SQLite. A concurrent
            // confirmation must not make us discard the only copy of its tail.
            let live = capture_history_preview(&active, session);
            let mut page = turn_reads::history(c, session, branch, position, limit)?;
            let durable_tail = if let Some((turn, _, _, Some(item))) = &live {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE turn_id=?1 AND position>=?2)",
                    params![turn.to_string(), i64::try_from(item.position).map_err(db)?],
                    |row| row.get(0),
                )
                .map_err(db)?
            } else {
                false
            };
            overlay_history_preview(&mut page, live, durable_tail);
            let max = crate::PAGE_BYTES / 1024;
            if page.items.len() > max {
                page.range.messages_complete = false;
                page.items.drain(..page.items.len() - max);
            }
            let per_item =
                (crate::PAGE_BYTES / page.items.len().max(1)).min(crate::MESSAGE_TEXT_BYTES);
            for item in &mut page.items {
                if let crate::ItemPreview::Message {
                    content,
                    has_detail,
                    ..
                } = &mut item.body
                {
                    let mut remaining = per_item;
                    for content in content {
                        if let crate::MessageContentView::Text { text, truncated } = content {
                            if text.len() > remaining {
                                let mut end = remaining;
                                while !text.is_char_boundary(end) {
                                    end -= 1;
                                }
                                text.truncate(end);
                                *truncated = true;
                                *has_detail = true;
                            }
                            remaining = remaining.saturating_sub(text.len());
                        }
                    }
                }
            }
            Ok(page)
        })
        .await
    }
    pub async fn timeline_page(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        turn: TurnId,
        position: crate::ItemPosition,
    ) -> Result<crate::TimelinePage> {
        self.read_process(
            ProcessTarget {
                observed,
                session,
                branch,
                turn,
            },
            move |read| read.timeline(&position),
        )
        .await
    }
    pub async fn group_items_page(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        turn: TurnId,
        group: crate::ItemGroup,
        position: crate::ItemPosition,
    ) -> Result<crate::ItemPage> {
        self.read_process(
            ProcessTarget {
                observed,
                session,
                branch,
                turn,
            },
            move |read| read.group(&group, &position),
        )
        .await
    }
    async fn read_process<T: Send + 'static>(
        &self,
        target: ProcessTarget,
        select: impl Fn(ProcessRead<'_>) -> Result<Option<T>> + Send + Sync + 'static,
    ) -> Result<T> {
        let select = Arc::new(select);
        for _ in 0..3 {
            let active = self.active_parts.clone();
            let select = select.clone();
            let page = self
                .read(move |c| {
                    // Sample lightweight facts before the WAL snapshot. No active lock
                    // spans SQL; confirmed rows visible in this snapshot win overlap.
                    let parts = active
                        .read()
                        .get(&target.session)
                        .filter(|(turn, _)| *turn == target.turn)
                        .map(|(_, parts)| parts.clone());
                    let facts = parts
                        .as_ref()
                        .map(|parts| parts.lock().timeline_facts(target.turn))
                        .unwrap_or_default();
                    let owner = selected_owner(c, target.observed, target.session, target.branch)?;
                    let turn = transactions::get_turn(c, target.turn)?;
                    let last = visible_turn(c, &owner, &turn)?;
                    let live = turn.branch_id == target.branch
                        && matches!(turn.state, TurnState::Running { .. });
                    select(ProcessRead {
                        db: c,
                        target,
                        last,
                        facts: if live { &facts } else { &[] },
                        parts: if live { parts.as_ref() } else { None },
                    })
                })
                .await?;
            if let Some(page) = page {
                return Ok(page);
            }
        }
        Err(AppError::Conflict.into())
    }
    pub async fn item_overviews(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        turn: TurnId,
        item_ids: Vec<ItemId>,
    ) -> Result<Vec<crate::ItemOverview>> {
        let mut wanted = HashSet::new();
        let mut ids = Vec::new();
        for id in item_ids {
            if wanted.insert(id) {
                if wanted.len() > 32 {
                    return Err(AppError::PayloadTooLarge.into());
                }
                ids.push(id);
            }
        }
        let active = self.active_parts.clone();
        self.read(move |c| {
            // Take bounded live views before the first SQL statement, so a
            // confirmation visible in the snapshot always overrides them.
            let parts = active.read().get(&session).filter(|(id, _)| *id == turn).map(|(_, parts)| parts.clone());
            let temporary = parts.map(|parts| parts.lock().views_for(turn, &wanted)).unwrap_or_default();
            let mut temporary: std::collections::HashMap<_, _> = temporary.into_iter().map(|item| (item.id, item)).collect();
            let owner = selected_owner(c, observed, session, branch)?;
            let turn_record = transactions::get_turn(c, turn)?;
            let last = visible_turn(c, &owner, &turn_record)?;
            let live = turn_record.branch_id == branch && matches!(turn_record.state, TurnState::Running { .. })
                && matches!(transactions::get_branch(c, branch)?.head, Some(ash_core::TurnHead::Running { turn_id }) if turn_id == turn);
            let count = ids.len();
            let mut budget = crate::PAGE_BYTES;
            let mut slots = Vec::new();
            for (index, id) in ids.into_iter().enumerate() {
                let stored: Option<(SessionId, TurnId, u64)> = c.query_row(
                    "SELECT session_id,turn_id,position FROM items WHERE id=?1", [id.to_string()],
                    |row| Ok((self::id(row, "session_id")?, self::id(row, "turn_id")?, natural(row, "position")?)),
                ).optional().map_err(db)?;
                if let Some((stored_session, stored_turn, position)) = stored {
                    if stored_session != session || stored_turn != turn || last.is_some_and(|last| position > last) { continue; }
                    let allocation = (budget / (count - index)).min(crate::MESSAGE_TEXT_BYTES);
                    let mut remaining = allocation;
                    let item = turn_reads::overviews(c, session, turn, position, position.saturating_add(1), &mut remaining)?.into_iter().next();
                    budget -= allocation - remaining;
                    if let Some(item) = item { slots.push(turn_reads::SelectedItem::Stored(Box::new(item))); }
                } else if live {
                    if let Some(mut item) = temporary.remove(&id) {
                        let occupied: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM items WHERE turn_id=?1 AND position=?2)", params![turn.to_string(), i64::try_from(item.position).map_err(db)?], |row| row.get(0)).map_err(db)?;
                        if !occupied {
                            let allocation = (budget / (count - index)).min(crate::MESSAGE_TEXT_BYTES);
                            if let crate::ItemPreview::Message { content, has_detail, .. } = &mut item.body {
                                let mut remaining = allocation;
                                for value in content {
                                    if let crate::MessageContentView::Text { text, truncated } = value {
                                        let mut end = text.len().min(remaining);
                                        while !text.is_char_boundary(end) { end -= 1; }
                                        if end < text.len() {
                                            text.truncate(end);
                                            *truncated = true;
                                            *has_detail = true;
                                        }
                                        remaining -= end;
                                    }
                                }
                                budget -= allocation - remaining;
                            }
                            slots.push(turn_reads::SelectedItem::Stored(Box::new(item)));
                        }
                    }
                }
            }
            turn_reads::materialize_items(slots, |_| None)
        }).await
    }
    pub async fn item_detail(
        &self,
        observed: SessionId,
        session: SessionId,
        branch: BranchId,
        item: ItemId,
    ) -> Result<crate::ItemDetail> {
        let active = self.active_parts.clone();
        self.read(move |c| {
            // Sample before the first SQLite statement fixes the WAL snapshot.
            // A following confirmation therefore always wins over the sample.
            let source = active.read().get(&session).cloned();
            let sample = source.map(|(turn, parts)| (turn, parts.lock().item_detail(item, turn)));
            let owner = selected_owner(c, observed, session, branch)?;
            if let Some((turn, position)) = stored_item_position(c, session, item)? {
                if visible_in(c, &owner, turn)?.is_some_and(|last| position > last) {
                    return Err(AppError::NotFound.into());
                }
                let detail = turn_reads::detail(c, session, item)?;
                check_detail_size(&detail)?;
                return Ok(detail);
            }
            let (turn, detail) = sample.ok_or(AppError::NotFound)?;
            let head = transactions::get_branch(c, branch)?.head;
            if !matches!(head, Some(ash_core::TurnHead::Running { turn_id }) if turn_id == turn) {
                return Err(AppError::NotFound.into());
            }
            let detail = detail?.ok_or(AppError::NotFound)?;
            check_detail_size(&detail)?;
            Ok(detail)
        })
        .await
    }
    pub async fn queue_page(
        &self,
        session: SessionId,
        branch: BranchId,
        after: Option<ash_core::QueueOrder>,
    ) -> Result<crate::QueuePage> {
        self.read(move |c| turn_reads::queue(c, session, branch, after))
            .await
    }
    pub async fn public_inputs(
        &self,
        session: SessionId,
        ids: Vec<ItemId>,
    ) -> Result<Vec<crate::ItemOverview>> {
        if ids.len() > 32 {
            return Err(AppError::PayloadTooLarge.into());
        }
        self.read(move|c| {
            let mut budget=crate::PAGE_BYTES;
            ids.into_iter().map(|item| {
                let (turn,position):(TurnId,u64)=c.query_row("SELECT turn_id,position FROM items WHERE id=?1 AND session_id=?2 AND kind='message' AND json_type(body,'$.submission')='object'",params![item.to_string(),session.to_string()],|row|Ok((id(row,"turn_id")?,natural(row,"position")?))).optional().map_err(db)?.ok_or(AppError::NotFound)?;
                turn_reads::overviews(c,session,turn,position,position+1,&mut budget)?.into_iter().next().ok_or_else(||AppError::NotFound.into())
            }).collect()
        }).await
    }
    /// Read confirmed assistant text after a position in a visible turn.
    pub async fn confirmed_text_since(
        &self,
        session: SessionId,
        turn: TurnId,
        after: Option<u64>,
    ) -> Result<Vec<(u64, ItemId, String)>> {
        self.read(move |c| {
            let owner = get_session(c, session)?;
            let turn_record = transactions::get_turn(c, turn)?;
            let last = visible_turn(c, &owner, &turn_record)?;
            let after = after.map(i64::try_from).transpose().map_err(db)?;
            let last = last.map(i64::try_from).transpose().map_err(db)?;
            let rows: Vec<(u64, ItemId, String)> = query(
                c,
                "SELECT i.position, i.id, json_extract(v.value,'$.text') AS text
                 FROM (SELECT position, id, body FROM items
                       WHERE turn_id=?1 AND (?2 IS NULL OR position>?2)
                         AND (?3 IS NULL OR position<=?3) AND kind='message'
                         AND json_extract(body,'$.source.kind')='assistant'
                         AND EXISTS (SELECT 1 FROM json_each(body,'$.content') x
                                     WHERE json_extract(x.value,'$.kind')='text')
                       ORDER BY position LIMIT 256) i
                 JOIN json_each(i.body,'$.content') v
                 WHERE json_extract(v.value,'$.kind')='text'
                 ORDER BY i.position,CAST(v.key AS INTEGER)",
                params![turn.to_string(), after, last],
                |row| Ok((natural(row, "position")?, id(row, "id")?, row.get("text")?)),
            )?;
            let mut result: Vec<(u64, ItemId, String)> = Vec::new();
            for (position, item, text) in rows {
                match result.last_mut() {
                    Some((last, _, body)) if *last == position => body.push_str(&text),
                    _ => result.push((position, item, text)),
                }
            }
            Ok(result)
        })
        .await
    }
    pub async fn attachment(
        &self,
        session: SessionId,
        item: ItemId,
        index: u64,
    ) -> Result<crate::Attachment> {
        let active = self
            .active_parts
            .read()
            .get(&session)
            .map(|(_, parts)| parts.clone());
        if let Some(parts) = active {
            let parts = parts.lock();
            if let Some(part) = parts
                .parts
                .iter()
                .find(|part| ItemId::from(uuid::Uuid::from(part.id)) == item)
            {
                let image = match part.body.output() {
                    Some(ItemBody::Message { content, .. }) if index == 0 => {
                        match content.as_slice() {
                            [MessageContent::Image {
                                media_type, data, ..
                            }] => Some((media_type, data)),
                            _ => None,
                        }
                    }
                    Some(ItemBody::Tool {
                        progress:
                            ToolProgress::Finished {
                                result: Ok(output), ..
                            },
                        ..
                    }) => {
                        match usize::try_from(index)
                            .ok()
                            .and_then(|index| output.attachments.get(index))
                        {
                            Some(Content::Image { media_type, data }) => Some((media_type, data)),
                            _ => None,
                        }
                    }
                    _ => None,
                }
                .ok_or(AppError::NotFound)?;
                return Ok(crate::Attachment {
                    media_type: image.0.clone(),
                    data: image.1.clone(),
                });
            }
        }
        self.read(move|c| {
            require_visible_item(c, session, item)?;
            c.query_row("SELECT CASE WHEN i.kind='message' THEN json_extract(i.body,'$.content[' || ?3 || '].media_type') WHEN i.kind='tool' THEN json_extract(i.body,'$.progress.result.Ok.attachments[' || ?3 || '].Image.media_type') END AS media_type,b.data FROM items i JOIN item_images b ON b.item_id=i.id AND b.content_index=?3 WHERE i.id=?1 AND i.session_id=?2",params![item.to_string(),session.to_string(),integer(index)?],|row|Ok(crate::Attachment {media_type:row.get("media_type")?,data:row.get::<_,Vec<u8>>("data")?.into()})).optional().map_err(db)?.ok_or_else(||AppError::NotFound.into())
        }).await
    }
    /// A trusted, explicit complete export. RPC uses bounded history/item/detail reads instead.
    #[cfg(test)]
    pub async fn history(&self, branch: BranchId) -> Result<Vec<(Turn, Vec<Item>)>> {
        self.context(branch, None).await
    }
    #[cfg(test)]
    pub async fn head_preview(&self, session: SessionId) -> Result<Option<crate::StepPreview>> {
        self.call(move |c| {
            let selected = get_session(c, session)?.selected_branch_id;
            head_preview(c, session, &transactions::get_branch(c, selected)?)
        })
        .await
    }

    pub(super) async fn read_metadata<T: Send + 'static>(
        &self,
        target: Option<SessionId>,
        select: impl FnOnce(MetadataRead<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.clone();
        self.read(move |db| select(store.sample_metadata(db, target)))
            .await
    }

    pub(super) fn sample_metadata<'a>(
        &self,
        db: &'a Connection,
        target: Option<SessionId>,
    ) -> MetadataRead<'a> {
        let stopping = self.control.read().clone();
        self.sample_metadata_with_control(db, target, stopping)
    }

    pub(super) fn sample_metadata_with_control<'a>(
        &self,
        db: &'a Connection,
        target: Option<SessionId>,
        stopping: LiveControl,
    ) -> MetadataRead<'a> {
        let parts = {
            let active = self.active_parts.read();
            match target {
                Some(id) => active
                    .get(&id)
                    .map(|(turn, parts)| (id, *turn, parts.clone()))
                    .into_iter()
                    .collect(),
                None => active
                    .iter()
                    .map(|(id, (turn, parts))| (*id, *turn, parts.clone()))
                    .collect::<Vec<_>>(),
            }
        };
        let live = parts
            .into_iter()
            .map(|(id, turn, parts)| {
                let parts = parts.lock();
                let step = parts.parts.iter().rev().find_map(|part| {
                    crate::StepPreview::from_part(part)
                        .map(|step| (ItemId::from(uuid::Uuid::from(part.id)), step))
                });
                (id, (turn, parts.usage, step))
            })
            .collect();
        MetadataRead { db, stopping, live }
    }

    pub async fn session_header(&self, id: SessionId) -> Result<crate::SessionView> {
        self.read_metadata(Some(id), move |read| {
            read.session(get_session(read.db, id)?)
        })
        .await
    }
    pub async fn session_branches(&self, id: SessionId) -> Result<Vec<crate::BranchView>> {
        self.read(move |c| {
            get_session(c, id)?;
            Ok(branch_records(c, id)?.iter().map(Into::into).collect())
        })
        .await
    }
    pub async fn session_collaboration(&self, id: SessionId) -> Result<Vec<crate::SessionView>> {
        self.read_metadata(None, move |read| {
            let session = get_session(read.db, id)?;
            select_sessions(read.db, None, Some(session.root_id), |session| {
                read.session(session)
            })
        })
        .await
    }
    pub(crate) async fn read_host_members(
        &self,
        source: ash_core::ItemRef,
    ) -> Result<Vec<crate::SessionView>> {
        self.read_metadata(None, move |read| {
            let owner = get_session(read.db, source.session_id)?;
            if read.stopping.is_stopping(&owner) { return Err(AppError::Busy.into()); }
            super::operations::validate_source(read.db, &source)?;
            let sessions = query(read.db, "SELECT * FROM sessions WHERE root_id=?1 AND (id=?2 OR id=?3 OR parent_id=?2) ORDER BY id",
                params![owner.root_id.to_string(), owner.id.to_string(), owner.parent_id.map(|id| id.to_string())], session)?;
            sessions.into_iter().map(|session| read.session(session)).collect()
        }).await
    }
    pub async fn project_sessions(&self, id: ProjectId) -> Result<Vec<crate::SessionView>> {
        self.read_metadata(None, move |read| {
            get_project(read.db, id)?;
            let roots = query(
                read.db,
                "SELECT * FROM sessions WHERE project_id=?1 AND parent_id IS NULL ORDER BY id",
                [id.to_string()],
                session,
            )?;
            roots.into_iter().map(|root| read.session(root)).collect()
        })
        .await
    }
    pub async fn archived_sessions(&self) -> Result<Vec<crate::SessionView>> {
        self.read_metadata(None, |read| {
            let sessions = query(
                read.db,
                "SELECT * FROM sessions WHERE archived=1 ORDER BY id",
                [],
                session,
            )?;
            sessions
                .into_iter()
                .map(|session| read.session(session))
                .collect()
        })
        .await
    }
    pub(super) fn branch_change_in(
        &self,
        db: &Connection,
        id: SessionId,
        draft: Option<ash_core::Input>,
    ) -> Result<crate::BranchChange> {
        let read = self.sample_metadata(db, Some(id));
        let session = read.session(get_session(db, id)?)?;
        let branches = branch_records(db, id)?.iter().map(Into::into).collect();
        Ok(crate::BranchChange {
            session,
            branches,
            draft,
        })
    }

    pub async fn session_headers(
        &self,
        project: Option<ProjectId>,
        root: Option<SessionId>,
    ) -> Result<Vec<crate::SessionView>> {
        self.read_metadata(None, move |read| {
            select_sessions(read.db, project, root, |session| read.session(session))
        })
        .await
    }
}

type LiveSession = (TurnId, Usage, Option<(ItemId, crate::StepPreview)>);

pub(super) struct MetadataRead<'a> {
    pub(super) db: &'a Connection,
    stopping: super::LiveControl,
    live: std::collections::HashMap<SessionId, LiveSession>,
}
impl MetadataRead<'_> {
    pub(super) fn session(&self, session: Session) -> Result<crate::SessionView> {
        let c = self.db;
        let live = &self.live;
        let stopping = &self.stopping;
        let running = c
            .query_row(
                "SELECT * FROM turns WHERE session_id=?1 AND state_kind='running'",
                [session.id.to_string()],
                turns::turn_row,
            )
            .optional()
            .map_err(db)?;
        let facts = SessionFacts::read(c, session, running.is_some())?;
        let SessionFacts {
            session,
            branch,
            workspace_id,
            last_result,
            queued,
            bot_enabled,
            dispatch_state,
            mut usage,
            head_preview,
        } = facts;
        let mut current_step = head_preview;
        let mut active_started_at = None;
        let mut active_turn_id = None;
        if let Some(turn) = running {
            if let TurnState::Running {
                started_at,
                usage: durable,
                ..
            } = &turn.state
            {
                active_turn_id = Some(turn.id);
                active_started_at = Some(started_at.clone());
                current_step = head_preview_in(c, session.id, &branch, true)?;
                if let Some((_, live_usage, step)) =
                    live.get(&session.id).filter(|(id, _, _)| *id == turn.id)
                {
                    usage = usage.saturating_add(Usage {
                        input_tokens: live_usage.input_tokens.saturating_sub(durable.input_tokens),
                        output_tokens: live_usage
                            .output_tokens
                            .saturating_sub(durable.output_tokens),
                        generation_ms: live_usage
                            .generation_ms
                            .saturating_sub(durable.generation_ms),
                    });
                    if let Some((item, step)) = step {
                        let confirmed: bool = c
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
                                [item.to_string()],
                                |r| r.get(0),
                            )
                            .map_err(db)?;
                        if !confirmed {
                            current_step = Some(step.clone());
                        }
                    }
                }
            }
        }
        let child_count = c
            .query_row(
                "SELECT count(*) FROM sessions WHERE root_id=?1 AND parent_id=?2 AND archived=0",
                params![session.root_id.to_string(), session.id.to_string()],
                |row| row.get(0),
            )
            .map_err(db)?;
        Ok(crate::SessionView {
            stopping: stopping.is_stopping(&session),
            session,
            workspace_id,
            active_turn_id,
            active_started_at,
            last_result,
            queued,
            dispatch_enabled: dispatch_state.is_enabled(),
            bot_enabled,
            usage,
            current_step,
            child_count,
        })
    }
}

struct SessionFacts {
    pub session: Session,
    pub branch: TurnBranch,
    pub workspace_id: ProjectId,
    pub last_result: Option<TurnResult>,
    pub queued: usize,
    pub bot_enabled: Option<bool>,
    pub dispatch_state: super::DispatchState,
    pub usage: Usage,
    pub head_preview: Option<crate::StepPreview>,
}

impl SessionFacts {
    fn read(c: &Connection, session: Session, active: bool) -> Result<Self> {
        let id = session.id;
        let branch = transactions::get_branch(c, session.selected_branch_id)?;
        let workspace_id = workspaces::project_in(c, id)?;
        let last_result = last_result(c, &branch)?;
        let queued = queued_count(c, id)?;
        let bot_enabled = bots::bot_enabled(c, id)?;
        let dispatch_state = super::dispatch::state(c, id)?;
        let usage = session_usage(c, id)?;
        let head_preview = if active {
            None
        } else {
            head_preview(c, id, &branch)?
        };
        Ok(Self {
            session,
            branch,
            workspace_id,
            last_result,
            queued,
            bot_enabled,
            dispatch_state,
            usage,
            head_preview,
        })
    }
}

fn head_preview(
    c: &Connection,
    session: SessionId,
    branch: &TurnBranch,
) -> Result<Option<crate::StepPreview>> {
    head_preview_in(c, session, branch, false)
}
fn head_preview_in(
    c: &Connection,
    session: SessionId,
    branch: &TurnBranch,
    current_only: bool,
) -> Result<Option<crate::StepPreview>> {
    let mut ancestry =
        branch_order::ReadAncestry::new(branch_order::endpoint(branch.head.as_ref()));
    while let Some((turn, cursor)) = ancestry.step()? {
        let record = transactions::get_turn(c, turn)?;
        if record.session_id != session {
            return Err(AppError::Conflict.into());
        }
        let limit = match cursor {
            TurnCursor::ThroughItem { item_id, .. } => Some(
                c.query_row(
                    "SELECT position FROM items WHERE id=?1 AND turn_id=?2",
                    params![item_id.to_string(), turn.to_string()],
                    |row| natural(row, "position"),
                )
                .map_err(db)?,
            ),
            TurnCursor::EndOfTurn { .. } => None,
        };
        let position: Option<u64> = c.query_row(
            "SELECT position FROM items WHERE turn_id=?1 AND (?2 IS NULL OR position<=?2) AND (kind IN ('reasoning','tool','summary') OR (kind='message' AND json_extract(body,'$.source.kind')='assistant' AND json_type(body,'$.submission')='null')) ORDER BY position DESC LIMIT 1",
            params![turn.to_string(), limit.map(integer).transpose()?],
            |row| natural(row, "position"),
        ).optional().map_err(db)?;
        if let Some(position) = position {
            let mut budget = crate::preview::PREVIEW_CHARS;
            let public =
                turn_reads::overviews(c, session, turn, position, position + 1, &mut budget)?;
            if let Some(preview) = public.first().and_then(crate::StepPreview::from_overview) {
                return Ok(Some(preview));
            }
        }
        // A running execution's preview must not inherit a previous turn's step.
        if current_only {
            break;
        }
        // A head with no public step can fall back to its exact parent prefix.
        if !matches!(
            record.state,
            TurnState::Running { .. } | TurnState::Finished { .. }
        ) {
            break;
        }
        ancestry.follow(&record.state)?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{InputMode, Part};
    use std::time::Duration;

    thread_local! {
        static BRANCH_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        static TURN_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[tokio::test]
    async fn running_header_loads_selected_branch_once() {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                "input".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, turn) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let sampled_store = store.clone();
        let (view, queries) = store
            .read(move |db| {
                BRANCH_READS.set(0);
                db.trace_v2(
                    TraceEventCodes::SQLITE_TRACE_STMT,
                    Some(|event| {
                        if let TraceEvent::Stmt(stmt, _) = event {
                            if stmt.sql().starts_with("SELECT * FROM branches WHERE id=") {
                                BRANCH_READS.set(BRANCH_READS.get() + 1);
                            }
                        }
                    }),
                );
                let view = sampled_store
                    .sample_metadata(db, Some(session))
                    .session(get_session(db, session)?)?;
                let queries = BRANCH_READS.get();
                db.trace_v2(TraceEventCodes::empty(), None);
                Ok((view, queries))
            })
            .await
            .unwrap();
        assert_eq!(view.active_turn_id, Some(turn.id));
        assert_eq!(queries, 1);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn history_and_debug_reuse_branch_and_turn_reads() {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                "input".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, turn) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let turn = turn.id;
        let (branches, probes) = store
            .read(move |db| {
                BRANCH_READS.set(0);
                TURN_PROBES.set(0);
                db.trace_v2(
                    TraceEventCodes::SQLITE_TRACE_STMT,
                    Some(|event| {
                        if let TraceEvent::Stmt(stmt, _) = event {
                            let sql = stmt.sql();
                            if sql.starts_with("SELECT * FROM branches WHERE id=") {
                                BRANCH_READS.set(BRANCH_READS.get() + 1);
                            }
                            if sql.starts_with("SELECT EXISTS(SELECT 1 FROM turns WHERE id=") {
                                TURN_PROBES.set(TURN_PROBES.get() + 1);
                            }
                        }
                    }),
                );
                turn_reads::history(
                    db,
                    session,
                    branch,
                    crate::HistoryPosition::Latest,
                    crate::HistoryLimit::default(),
                )?;
                let branches = BRANCH_READS.get();
                debug_reads::items(db, session, Some(branch), turn, crate::ItemPosition::Latest)?;
                let probes = TURN_PROBES.get();
                db.trace_v2(TraceEventCodes::empty(), None);
                Ok((branches, probes))
            })
            .await
            .unwrap();
        assert_eq!(branches, 1);
        assert_eq!(probes, 0);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn history_and_process_reads_preserve_session_and_branch_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let first = crate::tests::store_root(&store, dir.path()).await;
        let second = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(first).await.unwrap().selected_branch_id;
        let other_branch = store.session(second).await.unwrap().selected_branch_id;
        let history = |session, branch| {
            store.history_page(
                session,
                branch,
                crate::HistoryPosition::Latest,
                crate::HistoryLimit::default(),
            )
        };
        assert!(matches!(
            history(first, other_branch).await,
            Err(AshError::App(AppError::Forbidden))
        ));
        assert!(matches!(
            history(first, BranchId::new()).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store
            .send_mode(
                other_branch,
                ItemId::new(),
                "input".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, other_turn) = store
            .claim_authorized(other_branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let cursor = crate::ItemCursor {
            turn_id: other_turn.id,
            item_id: ItemId::new(),
            position: 0,
        };
        let group = crate::ItemGroup {
            start: cursor,
            end: cursor,
        };
        assert!(matches!(
            store
                .group_items_page(
                    first,
                    first,
                    branch,
                    other_turn.id,
                    group.clone(),
                    crate::ItemPosition::Latest
                )
                .await,
            Err(AshError::App(AppError::Forbidden))
        ));
        assert!(matches!(
            store
                .group_items_page(
                    first,
                    first,
                    other_branch,
                    other_turn.id,
                    group,
                    crate::ItemPosition::Latest
                )
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(matches!(
            store
                .debug_items(first, None, other_turn.id, crate::ItemPosition::Latest)
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn session_header_does_not_read_an_unrelated_child() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let root = crate::tests::store_root(&store, dir.path()).await;
        let mut child = store.session(root).await.unwrap();
        child.id = SessionId::new();
        child.parent_id = Some(root);
        child.selected_branch_id = BranchId::new();
        store.create_session(child.clone()).await.unwrap();
        let child_id = child.id;
        store
            .call(move |db| {
                db.execute(
                    "UPDATE sessions SET config='not-json' WHERE id=?1",
                    [child_id.to_string()],
                )
                .map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(store.session_header(root).await.unwrap().session.id, root);
        assert_eq!(store.session_branches(root).await.unwrap().len(), 1);
        assert!(store.session_collaboration(root).await.is_err());
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn item_overview_batch_bounds_live_text_and_omits_revoked_items() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                "input".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, turn) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let mut parts = crate::active_parts::ActiveParts::default();
        parts.start_position = 1;
        let mut ids = Vec::new();
        for _ in 0..32 {
            let part = Part::text("é".repeat(crate::MESSAGE_TEXT_BYTES));
            ids.push(ItemId::from(uuid::Uuid::from(part.id)));
            parts.put(part, false).unwrap();
        }
        let parts = Arc::new(parking_lot::Mutex::new(parts));
        store
            .active_parts
            .write()
            .insert(session, (turn.id, parts.clone()));
        let items = store
            .item_overviews(session, session, branch, turn.id, ids.clone())
            .await
            .unwrap();
        assert_eq!(items.len(), 32);
        let total: usize = items
            .iter()
            .map(|item| match &item.body {
                crate::ItemPreview::Message { content, .. } => content
                    .iter()
                    .map(|content| match content {
                        crate::MessageContentView::Text { text, .. } => text.len(),
                        _ => 0,
                    })
                    .sum::<usize>(),
                _ => 0,
            })
            .sum();
        assert!(total <= crate::PAGE_BYTES);
        assert!(items.iter().all(|item| matches!(&item.body,
            crate::ItemPreview::Message { content, has_detail: true, .. }
                if matches!(&content[0], crate::MessageContentView::Text { text, truncated: true } if text.is_char_boundary(text.len()))
        )));
        parts.lock().clear(false);
        assert!(store
            .item_overviews(session, session, branch, turn.id, ids)
            .await
            .unwrap()
            .is_empty());
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn confirmed_text_since_catches_up_in_position_order_and_respects_branch_cut() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        let input = ItemId::new();
        store
            .send_mode(
                branch,
                input,
                "input".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, turn) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let first = Part::text("first");
        let second = Part::text("second");
        let first_id = ItemId::from(uuid::Uuid::from(first.id));
        let second_id = ItemId::from(uuid::Uuid::from(second.id));
        let items = [first, second]
            .into_iter()
            .enumerate()
            .map(|(index, part)| Item {
                id: ItemId::from(uuid::Uuid::from(part.id)),
                session_id: session,
                turn_id: turn.id,
                position: index as u64 + 1,
                body: part.body.output().unwrap().clone(),
                provider: None,
            })
            .collect();
        store
            .confirm(
                turn.id,
                transactions::Confirmation {
                    expected_next_position: 1,
                    items,
                    consume: Vec::new(),
                    accept_initial: true,
                    usage: Usage::default(),
                },
                Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .confirmed_text_since(session, turn.id, None)
                .await
                .unwrap(),
            [
                (1, first_id, "first".into()),
                (2, second_id, "second".into())
            ]
        );
        assert_eq!(
            store
                .confirmed_text_since(session, turn.id, Some(1))
                .await
                .unwrap(),
            [(2, second_id, "second".into())]
        );
        assert!(store
            .confirmed_text_since(session, turn.id, Some(2))
            .await
            .unwrap()
            .is_empty());
        store
            .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
            .await
            .unwrap();
        let fork = BranchId::new();
        let revision = store.session(session).await.unwrap().revision;
        store
            .fork(
                session,
                fork,
                Some(TurnCursor::ThroughItem {
                    turn_id: turn.id,
                    item_id: first_id,
                }),
                revision,
            )
            .await
            .unwrap();
        let revision = store.session(session).await.unwrap().revision;
        store.select_branch(session, fork, revision).await.unwrap();
        assert_eq!(
            store
                .confirmed_text_since(session, turn.id, None)
                .await
                .unwrap(),
            [(1, first_id, "first".into())]
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn process_read_reopens_snapshot_when_its_temporary_item_is_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = crate::tests::store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        let input = ItemId::new();
        store
            .send_mode(
                branch,
                input,
                "input".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, turn) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let part = Part::text("temporary answer");
        let item = ItemId::from(uuid::Uuid::from(part.id));
        let body = part.body.output().unwrap().clone();
        let mut parts = crate::active_parts::ActiveParts::default();
        parts.start_position = 1;
        parts.put(part, false).unwrap();
        let parts = Arc::new(parking_lot::Mutex::new(parts));
        store
            .active_parts
            .write()
            .insert(session, (turn.id, parts.clone()));

        let missing = ItemId::new();
        let previews = store
            .item_overviews(session, session, branch, turn.id, vec![item, missing, item])
            .await
            .unwrap();
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].id, item);
        assert_eq!(previews[0].durability, crate::ItemDurability::Temporary);
        assert!(matches!(
            store
                .item_overviews(
                    session,
                    session,
                    branch,
                    turn.id,
                    (0..33).map(|_| ItemId::new()).collect()
                )
                .await,
            Err(AshError::App(AppError::PayloadTooLarge))
        ));
        assert_eq!(
            store
                .item_overviews(session, session, branch, turn.id, vec![item; 33])
                .await
                .unwrap()
                .len(),
            1
        );
        let other = crate::tests::store_root(&store, dir.path()).await;
        assert!(matches!(
            store
                .item_overviews(other, session, branch, turn.id, vec![item])
                .await,
            Err(AshError::App(AppError::Forbidden))
        ));
        let other_branch = store.session(other).await.unwrap().selected_branch_id;
        assert!(matches!(
            store
                .item_overviews(session, session, other_branch, turn.id, vec![item])
                .await,
            Err(AshError::App(AppError::Conflict))
        ));

        assert!(store
            .confirmed_text_since(session, turn.id, None)
            .await
            .unwrap()
            .is_empty());

        let (reading, started) = oneshot::channel();
        let (release, paused) = oneshot::channel();
        let gate = parking_lot::Mutex::new(Some((reading, paused)));
        let target = ProcessTarget {
            observed: session,
            session,
            branch,
            turn: turn.id,
        };
        let read = tokio::spawn({
            let store = store.clone();
            async move {
                store
                    .read_process(target, move |read| {
                        if let Some((reading, paused)) = gate.lock().take() {
                            reading.send(()).unwrap();
                            paused.blocking_recv().unwrap();
                        }
                        read.timeline(&crate::ItemPosition::Latest)
                    })
                    .await
            }
        });
        let deadline = Duration::from_secs(5);
        tokio::time::timeout(deadline, started)
            .await
            .unwrap()
            .unwrap();
        let committed = tokio::time::timeout(
            deadline,
            store.confirm(
                turn.id,
                transactions::Confirmation {
                    expected_next_position: 1,
                    items: vec![Item {
                        id: item,
                        session_id: session,
                        turn_id: turn.id,
                        position: 1,
                        body,
                        provider: None,
                    }],
                    consume: Vec::new(),
                    accept_initial: true,
                    usage: Usage::default(),
                },
                Default::default(),
            ),
        )
        .await;
        parts.lock().discard_confirmed();
        release.send(()).unwrap();
        committed.unwrap().unwrap();
        let page = tokio::time::timeout(deadline, read)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let answer = page
            .rows
            .iter()
            .filter_map(|row| match row {
                crate::TimelineRow::Item { item: overview } if overview.id == item => {
                    Some(overview.durability)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(answer, [crate::ItemDurability::Confirmed]);
        let previews = store
            .item_overviews(session, session, branch, turn.id, vec![item, missing])
            .await
            .unwrap();
        assert_eq!(previews.len(), 1);
        assert_eq!(previews[0].id, item);
        assert_eq!(previews[0].durability, crate::ItemDurability::Confirmed);

        assert_eq!(
            store
                .confirmed_text_since(session, turn.id, None)
                .await
                .unwrap(),
            [(1, item, "temporary answer".to_owned())],
        );
        store
            .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
            .await
            .unwrap();
        store.active_parts.write().remove(&session);
        let fork = BranchId::new();
        let revision = store.session(session).await.unwrap().revision;
        store
            .fork(
                session,
                fork,
                Some(TurnCursor::ThroughItem {
                    turn_id: turn.id,
                    item_id: input,
                }),
                revision,
            )
            .await
            .unwrap();
        let revision = store.session(session).await.unwrap().revision;
        store.select_branch(session, fork, revision).await.unwrap();
        let cut = store
            .item_overviews(session, session, fork, turn.id, vec![input, item])
            .await
            .unwrap();
        assert_eq!(cut.iter().map(|item| item.id).collect::<Vec<_>>(), [input]);
        assert!(matches!(
            store
                .item_overviews(session, session, branch, turn.id, vec![input])
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        store.close().await.unwrap();
    }
}
