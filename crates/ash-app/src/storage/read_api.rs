//! App reads share the bounded target queries; complete facts are explicit Rust-only exports.
use super::*;
#[cfg(test)]
use ash_core::{Item, Turn};
use ash_core::{ItemId, TurnBranch, TurnCursor, TurnId, TurnResult, TurnState};
use std::collections::HashSet;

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
    if turn_record.session_id != owner.id {
        return Err(AppError::Forbidden.into());
    }
    if matches!(
        turn_record.state,
        TurnState::Pending { .. } | TurnState::Withdrawn { .. }
    ) && turn_record.branch_id == owner.selected_branch_id
    {
        return Ok(Some(0));
    }
    turn_reads::visible_limit(c, owner.selected_branch_id, turn)
}

fn visible_from_root(
    c: &Connection,
    root: SessionId,
    session: SessionId,
    turn: TurnId,
) -> Result<Option<u64>> {
    let owner = get_session(c, session)?;
    if owner.root_id != root {
        return Err(AppError::Forbidden.into());
    }
    visible_in(c, &owner, turn)
}

fn require_visible_item(c: &Connection, session: SessionId, item: ItemId) -> Result<()> {
    let (turn, position): (TurnId, u64) = c
        .query_row(
            "SELECT turn_id,position FROM items WHERE id=?1 AND session_id=?2",
            params![item.to_string(), session.to_string()],
            |row| Ok((id(row, "turn_id")?, natural(row, "position")?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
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
        self.call(move |c| debug_reads::history(c, session, branch, before))
            .await
    }
    pub async fn debug_items(
        &self,
        session: SessionId,
        branch: Option<BranchId>,
        turn: TurnId,
        position: crate::ItemPosition,
    ) -> Result<crate::ItemPage> {
        self.call(move |c| debug_reads::items(c, session, branch, turn, position))
            .await
    }
    pub async fn debug_item_detail(
        &self,
        session: SessionId,
        branch: Option<BranchId>,
        item: ItemId,
    ) -> Result<crate::ItemDetail> {
        self.call(move |c| debug_reads::detail(c, session, branch, item))
            .await
    }

    pub async fn history_page(
        &self,
        session: SessionId,
        branch: BranchId,
        position: crate::HistoryPosition,
        limit: crate::HistoryLimit,
    ) -> Result<crate::TurnHistoryPage> {
        self.call(move |c| {
            if transactions::get_branch(c, branch)?.session_id != session {
                return Err(AppError::Forbidden.into());
            }
            turn_reads::history(c, branch, position, limit)
        })
        .await
    }
    pub async fn timeline_page(
        &self,
        root: SessionId,
        session: SessionId,
        turn: TurnId,
        position: crate::ItemPosition,
        live_facts: Vec<super::timeline::Fact>,
    ) -> Result<super::timeline::SelectedTimeline> {
        self.call(move |c| {
            let last = visible_from_root(c, root, session, turn)?;
            let (workspace, root) = super::workspaces::stats_workspace(c, session)?;
            super::timeline::select_page(
                c,
                session,
                turn,
                position,
                last,
                &live_facts,
                (workspace, &root),
            )
        })
        .await
    }
    pub async fn group_items_page(
        &self,
        root: SessionId,
        session: SessionId,
        turn: TurnId,
        group: crate::ItemGroup,
        position: crate::ItemPosition,
        live_facts: Vec<super::timeline::Fact>,
    ) -> Result<super::turn_reads::SelectedPage> {
        self.call(move |c| {
            let last = visible_from_root(c, root, session, turn)?;
            super::timeline::select_group_items(
                c,
                session,
                turn,
                position,
                group,
                last,
                &live_facts,
            )
        })
        .await
    }
    pub async fn item_detail(&self, session: SessionId, item: ItemId) -> Result<crate::ItemDetail> {
        self.call(move |c| {
            require_visible_item(c, session, item)?;
            let detail = turn_reads::detail(c, session, item)?;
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
        self.call(move |c| turn_reads::queue(c, session, branch, after))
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
        self.call(move|c| {
            let mut budget=crate::PAGE_BYTES;
            ids.into_iter().map(|item| {
                let (turn,position):(TurnId,u64)=c.query_row("SELECT turn_id,position FROM items WHERE id=?1 AND session_id=?2 AND kind='message' AND json_type(body,'$.submission')='object'",params![item.to_string(),session.to_string()],|row|Ok((id(row,"turn_id")?,natural(row,"position")?))).optional().map_err(db)?.ok_or(AppError::NotFound)?;
                turn_reads::overviews(c,session,turn,position,position+1,&mut budget)?.into_iter().next().ok_or_else(||AppError::NotFound.into())
            }).collect()
        }).await
    }
    pub async fn confirmed_text(
        &self,
        turn: TurnId,
        ids: Vec<ItemId>,
    ) -> Result<Vec<(ItemId, String)>> {
        if ids.len() > 256 {
            return Err(AppError::PayloadTooLarge.into());
        }
        self.call(move|c| {
            transactions::get_turn(c,turn)?;
            let rows:Vec<(ItemId,String)>=query(c,"SELECT i.id,json_extract(v.value,'$.text') AS text FROM items i JOIN json_each(?2) wanted ON i.id=wanted.value JOIN json_each(i.body,'$.content') v WHERE i.turn_id=?1 AND i.kind='message' AND json_extract(v.value,'$.kind')='text' ORDER BY i.position,CAST(v.key AS INTEGER)",params![turn.to_string(),encode(&ids)?],|row|Ok((id(row,"id")?,row.get("text")?)))?;
            let mut result:Vec<(ItemId,String)>=Vec::new();
            for (id,text) in rows {match result.last_mut() {Some((last,body)) if *last==id=>{body.push('\n');body.push_str(&text)},_=>result.push((id,text))}}
            Ok(result)
        }).await
    }
    pub async fn attachment(
        &self,
        session: SessionId,
        item: ItemId,
        index: u64,
    ) -> Result<crate::Attachment> {
        self.call(move|c| {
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

    pub async fn session_facts(&self, session: Session, active: bool) -> Result<SessionFacts> {
        self.call(move |c| SessionFacts::read(c, session, active))
            .await
    }

    pub async fn sessions_with_facts(
        &self,
        project: Option<ProjectId>,
        root: Option<SessionId>,
        active: HashSet<SessionId>,
    ) -> Result<Vec<SessionFacts>> {
        self.call(move |c| {
            select_sessions(c, project, root, |session| {
                let active = active.contains(&session.id);
                SessionFacts::read(c, session, active)
            })
        })
        .await
    }
}

pub(crate) struct SessionFacts {
    pub session: Session,
    pub workspace_id: ProjectId,
    pub last_result: Option<TurnResult>,
    pub queued: usize,
    pub bot_enabled: Option<bool>,
    pub usage: Usage,
    pub head_preview: Option<crate::StepPreview>,
}

impl SessionFacts {
    fn read(c: &Connection, session: Session, active: bool) -> Result<Self> {
        let id = session.id;
        let branch = transactions::get_branch(c, session.selected_branch_id)?;
        Ok(Self {
            session,
            workspace_id: workspaces::project_in(c, id)?,
            last_result: last_result(c, &branch)?,
            queued: queued_count(c, id)?,
            bot_enabled: bots::bot_enabled(c, id)?,
            usage: session_usage(c, id)?,
            head_preview: if active {
                None
            } else {
                head_preview(c, id, &branch)?
            },
        })
    }
}

fn head_preview(
    c: &Connection,
    session: SessionId,
    branch: &TurnBranch,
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
