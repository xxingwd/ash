//! Public history pages, selected-path detail and attachments.
use super::*;
use crate::{
    session_publication::{content_bytes, validate_content},
    Attachment,
};

pub const HISTORY_PAGE_LIMIT: usize = 50;

#[derive(Clone, Copy)]
pub enum HistoryCut {
    Head,
    Fixed(Option<Position>),
}

#[derive(Clone, Copy)]
pub enum HistoryDirection {
    Recent,
    Before(Position),
    After(Position),
}

#[derive(Clone, Copy)]
pub struct HistoryRead {
    pub cut: HistoryCut,
    pub direction: HistoryDirection,
    pub limit: usize,
}

/// Bounded ascending page within the selected branch's public history cut.
#[derive(Debug, PartialEq, Eq)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub elapsed_before: Vec<(Position, u64)>,
    pub through: Option<Position>,
    pub more: bool,
}

#[cfg(test)]
impl HistoryPage {
    pub(crate) fn tool_previews(&self) -> Vec<&str> {
        self.items
            .iter()
            .filter_map(|item| match item {
                HistoryItem::Tool(tool) => Some(tool.item.preview.as_ref()),
                _ => None,
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryItem {
    Message(Message),
    Error(ErrorItem),
    Reasoning(ConfirmedReasoning),
    Tool(crate::session_publication::ConfirmedTool),
    Summary(crate::session_publication::SummaryItem),
    Context(crate::session_publication::ContextItem),
}

impl HistoryItem {
    pub fn id(&self) -> ItemId {
        match self {
            Self::Message(message) => message.item.id,
            Self::Error(error) => error.id,
            Self::Reasoning(reasoning) => reasoning.item.id,
            Self::Tool(tool) => tool.item.id,
            Self::Summary(item) => item.id,
            Self::Context(item) => item.id,
        }
    }

    pub(super) fn break_before_mut(&mut self) -> &mut bool {
        match self {
            Self::Message(message) => &mut message.item.break_before,
            Self::Error(error) => &mut error.break_before,
            Self::Reasoning(reasoning) => &mut reasoning.item.break_before,
            Self::Tool(tool) => &mut tool.item.break_before,
            Self::Summary(item) => &mut item.break_before,
            Self::Context(item) => &mut item.break_before,
        }
    }

    pub(super) fn position(&self) -> Position {
        match self {
            Self::Message(message) => message.item.position,
            Self::Error(error) => error.position,
            Self::Reasoning(reasoning) => reasoning.item.position,
            Self::Tool(tool) => tool.item.position,
            Self::Summary(item) => item.position,
            Self::Context(item) => item.position,
        }
    }

    fn read_bytes(&self) -> Result<usize> {
        match self {
            Self::Message(message) => {
                validate_content(&message.item.content)?;
                Ok(content_bytes(&message.item.content) + 256)
            }
            Self::Error(error) => Ok(error.error.public().1.len() + 256),
            Self::Reasoning(reasoning)
                if reasoning.item.preview.len() <= MAX_REASONING_PREVIEW_BYTES =>
            {
                Ok(reasoning.item.preview.len() + 256)
            }
            Self::Reasoning(_) => Err(AppError::PayloadTooLarge.into()),
            Self::Summary(_) | Self::Context(_) => Ok(256),
            Self::Tool(tool) => Ok(tool.item.name.len()
                + tool.item.call_id.as_str().len()
                + tool.item.preview.len()
                + tool
                    .resource
                    .as_ref()
                    .map_or(0, ash_core::ToolResource::target_bytes)
                + 256),
        }
    }
}

pub enum ItemDetail {
    Message(MessageDetail),
    Reasoning(ReasoningDetail),
    Tool(ToolDetail),
    Summary(SummaryDetail),
}

pub struct ReasoningDetail {
    pub text: String,
    pub elapsed_seconds: u64,
}

pub(in crate::storage) fn item_detail(
    owner: Option<&SessionOwner>,
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
) -> Result<Option<ItemDetail>> {
    let selected = branch(c, scope)?;
    if let Some(owner) = owner {
        owner.check_scope(scope)?;
        owner.check_current(&selected)?;
        if let Some(draft) = owner.run.reasoning.get(&item) {
            return Ok(Some(ItemDetail::Reasoning(ReasoningDetail {
                text: draft.text.clone(),
                elapsed_seconds: draft
                    .finished_elapsed
                    .unwrap_or_else(|| draft.started.elapsed().as_secs()),
            })));
        }
        if owner.live_compaction(item) {
            return Ok(Some(ItemDetail::Summary(SummaryDetail::Empty)));
        }
        if let Some(tool) = owner.live_tool_detail(item) {
            return Ok(Some(ItemDetail::Tool(tool)));
        }
    }
    let mut stmt = c
        .prepare_cached(
            "SELECT body, preview, branch_id, position, kind FROM items
         WHERE id=?1 AND session_id=?2 AND position IS NOT NULL
           AND visibility='public' AND provider IS NULL",
        )
        .map_err(db)?;
    let mut rows = stmt
        .query(params![item.to_string(), scope.session_id.to_string()])
        .map_err(db)?;
    let row = rows.next().map_err(db)?.ok_or(AppError::NotFound)?;
    let owner = id::<BranchId>(row, "branch_id").map_err(db)?;
    let at = position(row, "position").map_err(db)?;
    let (Some(at), Some(head)) = (at, selected.head) else {
        return Err(AppError::NotFound.into());
    };
    if Some(at) > selected.history_head || owner_at(c, scope, head, at)? != Some(owner) {
        return Err(AppError::NotFound.into());
    }
    match row
        .get_ref("kind")
        .and_then(|v| Ok(v.as_str()?))
        .map_err(db)?
    {
        "message" => Ok(copy_target::message_detail(row)?.map(ItemDetail::Message)),
        "summary" => Ok(Some(ItemDetail::Summary(compaction::read_detail(
            row,
            BranchScope {
                branch_id: owner,
                ..scope
            },
        )?))),
        "tool" => Ok(Some(ItemDetail::Tool(tool::read_detail(row)?))),
        "reasoning" => {
            let body = reasoning_body(row, 0)?;
            Ok(Some(ItemDetail::Reasoning(ReasoningDetail {
                text: body.text,
                elapsed_seconds: body.elapsed_seconds,
            })))
        }
        _ => Ok(None),
    }
}

fn text_row(r: &Row<'_>) -> rusqlite::Result<Message> {
    let preview: TextPreview = crate::storage::decode(r.get("preview")?)?;
    let (content, source) = preview.parts();
    let position = position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(Message {
        item: ConfirmedMessage {
            id: id(r, "id")?,
            position,
            content,
            break_before: false,
        },
        source,
    })
}

fn item_row(r: &Row<'_>) -> rusqlite::Result<HistoryItem> {
    match r.get::<_, String>("kind")?.as_str() {
        "tool" => tool::read_preview(r),
        "summary" => compaction::read_preview(r),
        "context" => context::read_preview(r),
        "reasoning" => {
            let preview: ReasoningPreview = crate::storage::decode(r.get("preview")?)?;
            Ok(HistoryItem::Reasoning(ConfirmedReasoning {
                item: Reasoning {
                    break_before: false,
                    id: id(r, "id")?,
                    position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
                    preview: preview.preview.into(),
                    elapsed_seconds: preview.elapsed_seconds,
                },
                incomplete: preview.incomplete,
            }))
        }
        "message" => text_row(r).map(HistoryItem::Message),
        "error" => Ok(HistoryItem::Error(ErrorItem {
            break_before: false,
            id: id(r, "id")?,
            position: position(r, "position")?.ok_or(rusqlite::Error::InvalidQuery)?,
            error: ErrorInfo::from_code(&r.get::<_, String>("preview")?)
                .ok_or(rusqlite::Error::InvalidQuery)?,
        })),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

pub(in crate::storage) fn attachment(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
    index: u64,
) -> Result<Attachment> {
    let index = u32::try_from(index).map_err(|_| AppError::NotFound)? as usize;
    let selected = branch(c, scope)?;
    let key = item.to_string();
    let session = scope.session_id.to_string();
    let (owner, at) = c
        .query_row(
            "SELECT branch_id, position FROM items WHERE id=?1 AND session_id=?2
         AND kind IN ('message','tool') AND visibility='public'",
            params![key, session],
            |r| Ok((id::<BranchId>(r, "branch_id")?, position(r, "position")?)),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    let visible = match (at, selected.head) {
        (Some(at), Some(cut)) => owner_at(c, scope, cut, at)? == Some(owner),
        (Some(_), None) => false,
        (None, _) => owner == scope.branch_id && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue WHERE session_id=?1 AND branch_id=?2 AND item_id=?3)",
            params![session, scope.branch_id.to_string(), key], |r| r.get::<_, bool>(0),
        ).map_err(db)?,
    };
    if !visible {
        return Err(AppError::NotFound.into());
    }
    let media_type: String = c
        .query_row(
            "SELECT json_extract(slot,'$.media_type') FROM (
           SELECT CASE kind WHEN 'tool' THEN json_extract(tool_attachments,'$[' || ?2 || ']')
                 ELSE json_extract(body,'$.content[' || ?2 || ']') END AS slot
           FROM items WHERE id=?1
         ) WHERE json_extract(slot,'$.kind')='image'",
            params![key, index as i64],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    if !image_media_type(&media_type) {
        return Err(AppError::Conflict.into());
    }
    Ok(Attachment {
        media_type,
        data: image(c, item, index, MAX_INPUT_BYTES)?,
    })
}

pub(in crate::storage) fn history(
    tx: &Connection,
    scope: BranchScope,
    read: HistoryRead,
) -> Result<HistoryPage> {
    const BYTES: usize = 512 * 1024;
    if !(1..=HISTORY_PAGE_LIMIT).contains(&read.limit) {
        return Err(AppError::Conflict.into());
    }
    let selected = branch(tx, scope)?;
    let through = match read.cut {
        HistoryCut::Head => selected.history_head,
        HistoryCut::Fixed(through) => through,
    };
    let mut page = HistoryPage {
        items: Vec::new(),
        elapsed_before: Vec::new(),
        through,
        more: false,
    };
    let cursor = match read.direction {
        HistoryDirection::Before(at) | HistoryDirection::After(at) => Some(at),
        HistoryDirection::Recent => None,
    };
    if cursor > through || through > selected.history_head {
        return Err(AppError::Conflict.into());
    }
    let Some(through) = through else {
        return Ok(page);
    };
    let head = selected
        .head
        .ok_or_else(|| db("public flat head has no span"))?;
    // Resolve both positions against the actual selected path (including fixed
    // ancestor cuts), not just the numeric range or the writing branch.
    let end = span(tx, scope, head)?.public_anchor(tx, scope, through)?;
    let mut ranges = Vec::new();
    let (mut current, lower, upper) = match read.direction {
        HistoryDirection::Recent => (end, 1, through.get()),
        HistoryDirection::Before(at) => {
            let cursor = if at == through {
                end
            } else {
                end.public_anchor(tx, scope, at)?
            };
            (cursor, 1, at.get() - 1)
        }
        HistoryDirection::After(at) => {
            if at == through {
                return Ok(page);
            }
            // Keep the ranges visited on the way to the cursor for forward catch-up.
            let mut current = end;
            while at < current.first {
                ranges.push(current);
                current = current.parent(tx, scope)?.ok_or(AppError::Conflict)?;
            }
            current.public_anchor(tx, scope, at)?;
            (current, at.get() + 1, through.get())
        }
    };
    let forward = matches!(read.direction, HistoryDirection::After(_));
    let order = if forward { "ASC" } else { "DESC" };
    let mut stmt = tx
        .prepare(&format!(
            "SELECT id,position,kind,preview,tool_receipt FROM items WHERE session_id=?1 AND branch_id=?2
         AND position BETWEEN ?3 AND ?4 AND visibility='public' ORDER BY position {order} LIMIT ?5"
        ))
        .map_err(db)?;
    let session = scope.session_id.to_string();
    let mut used = 0;
    let mut read_range = |range: Span| -> Result<bool> {
        let first = range.first.get().max(lower);
        let last = range.cut.position.get().min(upper);
        if first > last {
            return Ok(false);
        }
        let start = page.items.len();
        let mut more = false;
        let mut rows = stmt
            .query(params![
                session,
                range.owner.to_string(),
                integer(first)?,
                integer(last)?,
                (read.limit + 1 - page.items.len()) as i64
            ])
            .map_err(db)?;
        while let Some(row) = rows.next().map_err(db)? {
            if page.items.len() == read.limit {
                more = true;
                break;
            }
            let item = item_row(row).map_err(db)?;
            used += item.read_bytes()?;
            if used > BYTES && !page.items.is_empty() {
                more = true;
                break;
            }
            page.items.push(item);
        }
        let items = page.items[start..].iter_mut();
        if forward {
            boundaries::project(tx, scope, range, items, &mut page.elapsed_before)?;
        } else {
            boundaries::project(tx, scope, range, items.rev(), &mut page.elapsed_before)?;
        }
        Ok(more)
    };
    if forward {
        for range in std::iter::once(current).chain(ranges.into_iter().rev()) {
            if read_range(range)? {
                page.more = true;
                break;
            }
        }
    } else {
        // Recent history stops at the first omitted row, without loading older spans.
        loop {
            if read_range(current)? {
                page.more = true;
                break;
            }
            let Some(parent) = current.parent(tx, scope)? else {
                break;
            };
            current = parent;
        }
        page.items.reverse();
        page.elapsed_before
            .sort_unstable_by_key(|(position, _)| *position);
    }
    Ok(page)
}
