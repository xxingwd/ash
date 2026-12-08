//! Lightweight, branch-bounded timeline grouping. Bodies and tool inputs stay in SQLite.
use super::{db, decode, id, natural, turn_reads, Result};
#[cfg(test)]
use crate::ItemOverview;
#[cfg(test)]
use crate::TimelineRow;
use crate::{ItemCursor, ItemGroup, ItemPosition, StatsAccumulator, StatsCoverage, TimelineRange};
use ash_core::{AppError, InputMode, ProjectId, SessionId, ToolResource, TurnId};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) struct Live<'a> {
    pub items: &'a [ItemOverview],
    pub facts: &'a [Fact],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fact {
    pub(crate) cursor: ItemCursor,
    pub(crate) direct: bool,
    active: bool,
    failed: bool,
    tool: Option<(String, Option<ToolResource>, bool)>,
    tool_preview: Option<crate::GroupToolPreview>,
}

enum Classification {
    Message {
        initial: bool,
        user_direct: bool,
        assistant: bool,
        text: bool,
        image: bool,
    },
    Reasoning {
        visible: bool,
        active: bool,
    },
    Tool {
        failed: bool,
        name: String,
        description: String,
        phase: crate::ItemPhase,
        resource: Option<ToolResource>,
        success: bool,
    },
    Summary {
        active: bool,
        failed: bool,
    },
    Context,
}
fn classify(cursor: ItemCursor, input: Classification) -> Option<Fact> {
    let (direct, active, failed, tool, tool_preview) = match input {
        Classification::Message {
            initial,
            user_direct,
            assistant,
            text,
            image,
        } => {
            if !initial && !text && !image {
                return None;
            }
            (
                initial || user_direct || (assistant && text),
                false,
                false,
                None,
                None,
            )
        }
        Classification::Reasoning { visible, active } => {
            if !visible {
                return None;
            }
            (false, active, false, None, None)
        }
        Classification::Tool {
            failed,
            name,
            description,
            phase,
            resource,
            success,
        } => (
            false,
            matches!(
                phase,
                crate::ItemPhase::Preparing | crate::ItemPhase::Running
            ),
            failed,
            Some((name.clone(), resource, success)),
            Some(crate::GroupToolPreview {
                name,
                description,
                phase,
            }),
        ),
        Classification::Summary { active, failed } => (false, active, failed, None, None),
        Classification::Context => (false, false, false, None, None),
    };
    Some(Fact {
        cursor,
        direct,
        active,
        failed,
        tool,
        tool_preview,
    })
}

pub(crate) fn from_part(
    part: &ash_core::Part,
    turn: TurnId,
    position: u64,
    active: bool,
) -> Option<Fact> {
    let cursor = ItemCursor {
        turn_id: turn,
        item_id: ash_core::ItemId::from(uuid::Uuid::from(part.id)),
        position,
    };
    from_body(cursor, part.body.output()?, active)
}

pub(crate) fn from_item(item: &ash_core::Item) -> Option<Fact> {
    use ash_core::{ItemBody, MessageContent, MessageSource};
    let cursor = ItemCursor {
        turn_id: item.turn_id,
        item_id: item.id,
        position: item.position,
    };
    if let ItemBody::Message {
        source,
        content,
        submission,
        ..
    } = &item.body
    {
        return classify(
            cursor,
            Classification::Message {
                initial: item.position == 0 && submission.is_some(),
                user_direct: matches!(source, MessageSource::User)
                    && submission.as_ref().is_some_and(|s| {
                        matches!(s.original_mode, InputMode::Steer | InputMode::Followup)
                    }),
                assistant: matches!(source, MessageSource::Assistant),
                text: content
                    .iter()
                    .any(|c| matches!(c, MessageContent::Text { text } if !text.trim().is_empty())),
                image: content
                    .iter()
                    .any(|c| matches!(c, MessageContent::Image { .. })),
            },
        );
    }
    let active = matches!(
        &item.body,
        ItemBody::Tool {
            progress: ash_core::ToolProgress::Preparing { .. }
                | ash_core::ToolProgress::Running { .. },
            ..
        } | ItemBody::Summary {
            progress: ash_core::ItemSummary::Running { .. }
        }
    );
    from_body(cursor, &item.body, active)
}

fn from_body(cursor: ItemCursor, body: &ash_core::ItemBody, active: bool) -> Option<Fact> {
    use ash_core::{ItemBody, ItemSummary, MessageContent, ToolProgress};
    let input = match body {
        ItemBody::Message { content, .. } => match content.as_slice() {
            [MessageContent::Text { text }] => Classification::Message {
                initial: false,
                user_direct: false,
                assistant: true,
                text: !text.trim().is_empty(),
                image: false,
            },
            [MessageContent::Image { .. }] => Classification::Message {
                initial: false,
                user_direct: false,
                assistant: true,
                text: false,
                image: true,
            },
            _ => return None,
        },
        ItemBody::Reasoning { text, .. } => Classification::Reasoning {
            visible: !text.trim().is_empty(),
            active,
        },
        ItemBody::Tool {
            name,
            preview,
            progress,
            ..
        } => {
            let success = matches!(progress, ToolProgress::Finished { result: Ok(_), .. });
            let resource = group_tool_resource(name, preview.resource.as_ref(), success);
            Classification::Tool {
                failed: matches!(progress, ToolProgress::Finished { result: Err(_), .. }),
                name: name.chars().take(crate::PREVIEW_CHARS).collect(),
                description: preview
                    .description
                    .chars()
                    .take(crate::preview::PREVIEW_CHARS)
                    .collect(),
                phase: crate::ItemPhase::tool(progress),
                resource,
                success,
            }
        }
        ItemBody::Summary { progress } => Classification::Summary {
            active,
            failed: matches!(progress, ItemSummary::Failed { .. }),
        },
        ItemBody::Context { .. } => Classification::Context,
        ItemBody::ContextBaseline { .. }
        | ItemBody::ResponseEnd { .. }
        | ItemBody::ContinuationReset => return None,
    };
    classify(cursor, input)
}

fn group_tool_resource(
    name: &str,
    resource: Option<&ToolResource>,
    success: bool,
) -> Option<ToolResource> {
    if !success || !matches!(name, "edit" | "write") {
        return None;
    }
    resource
        .filter(|resource| match resource {
            ToolResource::File { path, .. } | ToolResource::Edit { path } => path.len() <= 4096,
            ToolResource::Url { url } => url.len() <= 4096,
            ToolResource::Session { .. } => true,
        })
        .cloned()
}

// One stored topology predicate, shared by directory traversal and group validation/member reads.
// 0 = hidden, 1 = grouped, 2 = direct.
pub(super) const SHAPE: &str = concat!(
    "CASE kind WHEN 'message' THEN CASE
       WHEN position=0 AND json_extract(body,'$.submission.original_mode') IS NOT NULL THEN 2
       WHEN EXISTS(SELECT 1 FROM json_each(body,'$.content') x
                   WHERE json_extract(x.value,'$.kind')='text'
                     AND ", turn_reads::nonblank_text!("json_extract(x.value,'$.text')"), ")
         THEN CASE WHEN json_extract(body,'$.source.kind')='assistant'
                OR (json_extract(body,'$.source.kind')='user'
                    AND json_extract(body,'$.submission.original_mode') IN ('steer','followup'))
              THEN 2 ELSE 1 END
       WHEN EXISTS(SELECT 1 FROM json_each(body,'$.content') x WHERE json_extract(x.value,'$.kind')='image')
         THEN CASE WHEN json_extract(body,'$.source.kind')='user'
                    AND json_extract(body,'$.submission.original_mode') IN ('steer','followup') THEN 2 ELSE 1 END
       ELSE 0 END
     WHEN 'reasoning' THEN coalesce(", turn_reads::nonblank_text!("json_extract(body,'$.text')"), ",0)
     WHEN 'tool' THEN 1 WHEN 'context' THEN 1 WHEN 'summary' THEN 1 ELSE 0 END"
);

#[derive(Clone, Copy)]
struct StoredTurn<'a> {
    db: &'a Connection,
    session: SessionId,
    turn: TurnId,
    last: u64,
}
impl<'a> StoredTurn<'a> {
    fn new(db: &'a Connection, session: SessionId, turn: TurnId, last: Option<u64>) -> Self {
        Self {
            db,
            session,
            turn,
            last: last.unwrap_or(i64::MAX as u64),
        }
    }
    fn cursor(self, row: &rusqlite::Row<'_>) -> rusqlite::Result<ItemCursor> {
        Ok(ItemCursor {
            turn_id: self.turn,
            item_id: id(row, "id")?,
            position: natural(row, "position")?,
        })
    }
    fn bounds(self, lower: u64, upper: u64) -> Result<[rusqlite::types::Value; 4]> {
        Ok([
            self.session.to_string().into(),
            self.turn.to_string().into(),
            i64::try_from(lower).map_err(db)?.into(),
            i64::try_from(upper.min(self.last)).map_err(db)?.into(),
        ])
    }
    fn last_position(self) -> Result<Option<u64>> {
        self.db
            .prepare_cached(
                "SELECT position FROM items WHERE session_id=?1 AND turn_id=?2 AND position BETWEEN ?3 AND ?4 ORDER BY position DESC LIMIT 1",
            )
            .map_err(db)?
            .query_row(rusqlite::params_from_iter(self.bounds(0, self.last)?), |r| {
                natural(r, "position")
            })
            .optional()
            .map_err(db)
    }
    fn contains_visible_id(self, item: ash_core::ItemId) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM items
            WHERE session_id=?1 AND turn_id=?2 AND id=?3 AND position<=?4 AND ({SHAPE})>0)"
        );
        self.db
            .prepare_cached(&sql)
            .map_err(db)?
            .query_row(
                params![
                    self.session.to_string(),
                    self.turn.to_string(),
                    item.to_string(),
                    self.last as i64
                ],
                |r| r.get(0),
            )
            .map_err(db)
    }
    fn shapes(
        self,
        lower: u64,
        upper: u64,
        reverse: bool,
        mut visit: impl FnMut(Shape) -> bool,
    ) -> Result<bool> {
        if lower > upper.min(self.last) {
            return Ok(true);
        }
        let order = if reverse { "DESC" } else { "ASC" };
        let sql = format!(
            "SELECT id,position,({SHAPE})=2 AS direct FROM items
            WHERE session_id=?1 AND turn_id=?2 AND position BETWEEN ?3 AND ?4 AND ({SHAPE})>0
            ORDER BY position {order}"
        );
        let mut stmt = self.db.prepare_cached(&sql).map_err(db)?;
        let mut rows = stmt
            .query(rusqlite::params_from_iter(self.bounds(lower, upper)?))
            .map_err(db)?;
        while let Some(row) = rows.next().map_err(db)? {
            if !visit(Shape {
                cursor: self.cursor(row).map_err(db)?,
                direct: row.get("direct").map_err(db)?,
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn has_direct(self, lower: u64, upper: u64) -> Result<bool> {
        if lower > upper.min(self.last) {
            return Ok(false);
        }
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM items
            WHERE session_id=?1 AND turn_id=?2 AND position BETWEEN ?3 AND ?4 AND ({SHAPE})=2)"
        );
        self.db
            .prepare_cached(&sql)
            .map_err(db)?
            .query_row(
                rusqlite::params_from_iter(self.bounds(lower, upper)?),
                |row| row.get(0),
            )
            .map_err(db)
    }
    fn facts(self, lower: u64, upper: u64) -> Result<Vec<Fact>> {
        if lower > upper.min(self.last) {
            return Ok(Vec::new());
        }
        // Only stored topology and bounded metadata leave SQLite, never tool input/result or images.
        let sql = format!("SELECT id,position,({SHAPE})=2 AS direct,kind,
            substr(json_extract(body,'$.name'),1,{preview_chars}) AS name,
            substr(json_extract(body,'$.preview.description'),1,{description_chars}) AS description,
            CASE WHEN json_extract(body,'$.name') IN ('edit','write')
                  AND json_type(body,'$.progress.result.Ok') IS NOT NULL
                  AND length(CAST(coalesce(json_extract(body,'$.preview.resource.path'),json_extract(body,'$.preview.resource.url'),'') AS BLOB))<=4096
                 THEN json_extract(body,'$.preview.resource') END AS resource,
            json_extract(body,'$.progress.kind') AS phase,
            json_type(body,'$.progress.result.Ok') IS NOT NULL AS success
            FROM items WHERE session_id=?1 AND turn_id=?2 AND position BETWEEN ?3 AND ?4 AND ({SHAPE})>0 ORDER BY position", preview_chars = crate::PREVIEW_CHARS, description_chars = crate::preview::PREVIEW_CHARS);
        let mut stmt = self.db.prepare_cached(&sql).map_err(db)?;
        let rows = stmt
            .query_map(
                rusqlite::params_from_iter(self.bounds(lower, upper)?),
                |r| {
                    let kind: String = r.get("kind")?;
                    let phase: Option<String> = r.get("phase")?;
                    let phase = phase.as_deref();
                    let success: bool = r.get("success")?;
                    let is_tool = kind == "tool";
                    let active = (is_tool && phase == Some("preparing"))
                        || (matches!(kind.as_str(), "tool" | "summary")
                            && phase == Some("running"));
                    Ok(Fact {
                        cursor: self.cursor(r)?,
                        direct: r.get("direct")?,
                        active,
                        failed: (is_tool && phase == Some("finished") && !success)
                            || (kind == "summary" && phase == Some("failed")),
                        tool: if is_tool {
                            Some((
                                r.get::<_, Option<String>>("name")?.unwrap_or_default(),
                                r.get::<_, Option<String>>("resource")?
                                    .filter(|s| s != "null")
                                    .map(decode)
                                    .transpose()?,
                                success,
                            ))
                        } else {
                            None
                        },
                        tool_preview: if is_tool {
                            Some(crate::GroupToolPreview {
                                name: r.get::<_, Option<String>>("name")?.unwrap_or_default(),
                                description: r
                                    .get::<_, Option<String>>("description")?
                                    .unwrap_or_default(),
                                phase: match phase {
                                    Some("preparing") => crate::ItemPhase::Preparing,
                                    Some("running") => crate::ItemPhase::Running,
                                    Some("finished") if !success => crate::ItemPhase::Failed,
                                    _ => crate::ItemPhase::Finished,
                                },
                            })
                        } else {
                            None
                        },
                    })
                },
            )
            .map_err(db)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db)
    }
}

#[derive(Clone, Copy)]
struct Shape {
    cursor: ItemCursor,
    direct: bool,
}

impl From<&Fact> for Shape {
    fn from(fact: &Fact) -> Self {
        Self {
            cursor: fact.cursor,
            direct: fact.direct,
        }
    }
}

/// The branch-bounded stored stream plus the current execution's visible, temporary facts.
struct TurnWindow<'a> {
    stored: StoredTurn<'a>,
    last: u64,
    tail: Vec<&'a Fact>,
}
impl<'a> TurnWindow<'a> {
    fn new(mut stored: StoredTurn<'a>, temporary: &'a [Fact]) -> Result<Self> {
        let last = stored.last;
        let visible = || temporary.iter().filter(|fact| fact.cursor.position <= last);
        let mut tail = Vec::new();
        if visible().next().is_some() {
            // A seek, not a visibility scan: the live tail can be visited first even
            // when the physical end of the stored turn contains only hidden items.
            let stored_end = stored.last_position()?;
            stored.last = stored_end.unwrap_or(0);
            for fact in visible() {
                // Confirmation can overlap the snapshot of temporary facts. The
                // stored visible fact wins topology and stats, just as on a cold read.
                if stored_end.is_some_and(|end| fact.cursor.position <= end)
                    && stored.contains_visible_id(fact.cursor.item_id)?
                {
                    continue;
                }
                tail.push(fact);
            }
            tail.sort_by_key(|fact| fact.cursor.position);
        }
        Ok(Self { stored, last, tail })
    }

    fn tail(&self, lower: u64, upper: u64) -> &[&Fact] {
        let start = self
            .tail
            .partition_point(|fact| fact.cursor.position < lower);
        let tail = &self.tail[start..];
        let len = tail.partition_point(|fact| fact.cursor.position <= upper);
        &tail[..len]
    }

    fn shapes(
        &self,
        mut lower: u64,
        mut upper: u64,
        reverse: bool,
        mut visit: impl FnMut(Shape) -> bool,
    ) -> Result<()> {
        let tail = self.tail(lower, upper);
        // Bound each stored walk by the next live fact before seeking it. This
        // avoids reading through a stored gap just to emit a nearer live row.
        for index in 0..tail.len() {
            let fact = tail[if reverse {
                tail.len() - 1 - index
            } else {
                index
            }];
            let position = fact.cursor.position;
            let complete = if reverse {
                self.stored.shapes(position + 1, upper, true, &mut visit)?
            } else {
                position == 0 || self.stored.shapes(lower, position - 1, false, &mut visit)?
            };
            if !complete || !visit(fact.into()) {
                return Ok(());
            }
            if reverse {
                let Some(previous) = position.checked_sub(1) else {
                    return Ok(());
                };
                upper = previous;
            } else {
                lower = position + 1;
            }
        }
        self.stored.shapes(lower, upper, reverse, visit)?;
        Ok(())
    }

    fn first(&self, lower: u64, upper: u64, reverse: bool) -> Result<Option<Shape>> {
        let mut first = None;
        self.shapes(lower, upper, reverse, |shape| {
            first = Some(shape);
            false
        })?;
        Ok(first)
    }

    fn find(&self, cursor: ItemCursor) -> Result<Shape> {
        if cursor.turn_id != self.stored.turn || cursor.position > self.last {
            return Err(AppError::NotFound.into());
        }
        self.first(cursor.position, cursor.position, false)?
            .filter(|shape| shape.cursor == cursor)
            .ok_or_else(|| AppError::NotFound.into())
    }

    fn group_edge(&self, shape: Shape, reverse: bool) -> Result<ItemCursor> {
        let mut edge = shape.cursor;
        if !shape.direct {
            let (lower, upper) = if reverse {
                (0, edge.position)
            } else {
                (edge.position, self.last)
            };
            self.shapes(lower, upper, reverse, |neighbor| {
                if neighbor.direct {
                    return false;
                }
                edge = neighbor.cursor;
                true
            })?;
        }
        Ok(edge)
    }

    fn has_direct(&self, lower: u64, upper: u64) -> Result<bool> {
        Ok(self.tail(lower, upper).iter().any(|fact| fact.direct)
            || self.stored.has_direct(lower, upper)?)
    }

    fn facts(&self, lower: u64, upper: u64) -> Result<Vec<Fact>> {
        let mut facts = self.stored.facts(lower, upper)?;
        // Group totals do not depend on the order of the facts.
        facts.extend(self.tail(lower, upper).iter().copied().cloned());
        Ok(facts)
    }
}

#[cfg(test)]
fn facts(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    last: Option<u64>,
    temporary: &[Fact],
) -> Result<Vec<Fact>> {
    let mut result = StoredTurn::new(c, session, turn, last).facts(0, i64::MAX as u64)?;
    let stored_ids = result
        .iter()
        .map(|fact| fact.cursor.item_id)
        .collect::<std::collections::HashSet<_>>();
    result.extend(
        temporary
            .iter()
            .filter(|fact| {
                last.is_none_or(|last| fact.cursor.position <= last)
                    && !stored_ids.contains(&fact.cursor.item_id)
            })
            .cloned(),
    );
    result.sort_by_key(|f| f.cursor.position);
    Ok(result)
}

struct Span {
    start: ItemCursor,
    end: ItemCursor,
    direct: bool,
}
impl Span {
    fn new(shape: Shape) -> Self {
        Self {
            start: shape.cursor,
            end: shape.cursor,
            direct: shape.direct,
        }
    }
    #[cfg(test)]
    fn contains(&self, cursor: ItemCursor) -> bool {
        self.start.position <= cursor.position && cursor.position <= self.end.position
    }
    fn extend(&mut self, shape: Shape) {
        self.start = if shape.cursor.position < self.start.position {
            shape.cursor
        } else {
            self.start
        };
        self.end = if shape.cursor.position > self.end.position {
            shape.cursor
        } else {
            self.end
        };
    }
}

fn push_span(spans: &mut Vec<Span>, shape: Shape, limit: usize) -> bool {
    if let Some(span) = spans
        .last_mut()
        .filter(|span| !span.direct && !shape.direct)
    {
        span.extend(shape);
    } else if spans.len() < limit {
        spans.push(Span::new(shape));
    } else {
        return false;
    }
    true
}
fn group_row(
    span: &Span,
    facts: &[Fact],
    workspace: (ProjectId, &Path),
    coverage: StatsCoverage,
) -> SelectedRow {
    let mut stats = StatsAccumulator::new(workspace.0, workspace.1);
    for fact in facts {
        if let Some((name, resource, success)) = &fact.tool {
            stats.tool(name, resource.as_ref(), *success);
        }
    }
    let tool_preview = facts
        .iter()
        .filter_map(|fact| {
            fact.tool_preview
                .as_ref()
                .map(|tool| (fact.cursor.position, tool))
        })
        .max_by_key(|(position, _)| *position)
        .map(|(_, tool)| tool.clone());
    SelectedRow::Group {
        start: span.start,
        end: span.end,
        item_count: facts.len() as u64,
        stats: stats.snapshot(coverage),
        active: facts.iter().any(|fact| fact.active),
        tool_preview,
        failed: facts.iter().any(|fact| fact.failed),
    }
}

pub(crate) enum SelectedRow {
    Item(turn_reads::SelectedItem),
    Group {
        start: ItemCursor,
        end: ItemCursor,
        item_count: u64,
        stats: crate::TurnStats,
        active: bool,
        tool_preview: Option<crate::GroupToolPreview>,
        failed: bool,
    },
}
pub(crate) struct SelectedTimeline {
    pub range: TimelineRange,
    pub rows: Vec<SelectedRow>,
}

pub(super) fn select_page(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: ItemPosition,
    last: Option<u64>,
    live: &[Fact],
    workspace: (ProjectId, &Path),
) -> Result<SelectedTimeline> {
    let stored = StoredTurn::new(c, session, turn, last);
    let window = TurnWindow::new(stored, live)?;
    let mut empty = (0, None, None);
    let (lower, upper, reverse) = match position {
        ItemPosition::Latest => (0, window.last, true),
        ItemPosition::Before { cursor } => {
            let edge = window.group_edge(window.find(cursor)?, true)?;
            empty = (edge.position, None, Some(edge));
            // No predecessor exists below position zero.
            (
                u64::from(edge.position == 0),
                edge.position.saturating_sub(1),
                true,
            )
        }
        ItemPosition::Anchor { cursor } => {
            let edge = window.group_edge(window.find(cursor)?, true)?;
            (edge.position, window.last, false)
        }
        ItemPosition::After { cursor } => {
            let edge = window.group_edge(window.find(cursor)?, false)?;
            empty = (edge.position + 1, Some(edge), None);
            (edge.position + 1, window.last, false)
        }
    };
    let mut spans = Vec::with_capacity(crate::ITEM_LIMIT);
    let mut more = false;
    window.shapes(lower, upper, reverse, |shape| {
        more = !push_span(&mut spans, shape, crate::ITEM_LIMIT);
        !more
    })?;
    if reverse {
        spans.reverse();
    }
    let (before, after) = match (spans.first(), spans.last()) {
        (Some(_), Some(last)) if reverse => (
            more,
            window
                .first(last.end.position + 1, window.last, false)?
                .is_some(),
        ),
        (Some(first), Some(_)) => (
            match first.start.position.checked_sub(1) {
                Some(upper) => window.first(0, upper, true)?.is_some(),
                None => false,
            },
            more,
        ),
        _ => (false, false),
    };
    let range = page_range(stored, &spans, before, after, empty);
    render_page(
        stored,
        range,
        &spans,
        live,
        workspace,
        coverage(last),
        |span| window.facts(span.start.position, span.end.position),
    )
}

#[cfg(test)]
fn select_page_exact(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: ItemPosition,
    last: Option<u64>,
    live: &[Fact],
    workspace: (ProjectId, &Path),
) -> Result<SelectedTimeline> {
    let stored = StoredTurn::new(c, session, turn, last);
    let facts = facts(c, session, turn, last, live)?;
    let mut spans = Vec::new();
    for fact in &facts {
        push_span(
            &mut spans,
            Shape {
                cursor: fact.cursor,
                direct: fact.direct,
            },
            usize::MAX,
        );
    }
    let cursor = match position {
        ItemPosition::Latest => None,
        ItemPosition::Before { cursor }
        | ItemPosition::Anchor { cursor }
        | ItemPosition::After { cursor } => Some(cursor),
    };
    if cursor.is_some_and(|cursor| !facts.iter().any(|f| f.cursor == cursor)) {
        return Err(AppError::NotFound.into());
    }
    let pivot = || -> Result<usize> {
        cursor
            .and_then(|cursor| spans.iter().position(|span| span.contains(cursor)))
            .ok_or_else(|| AppError::NotFound.into())
    };
    let mut empty = (0, None, None);
    let (start, end) = match position {
        ItemPosition::Latest => (spans.len().saturating_sub(crate::ITEM_LIMIT), spans.len()),
        ItemPosition::Before { .. } => {
            let end = pivot()?;
            empty = (spans[end].start.position, None, Some(spans[end].start));
            (end.saturating_sub(crate::ITEM_LIMIT), end)
        }
        ItemPosition::Anchor { .. } => {
            let start = pivot()?;
            (start, (start + crate::ITEM_LIMIT).min(spans.len()))
        }
        ItemPosition::After { .. } => {
            let index = pivot()?;
            let edge = spans[index].end;
            empty = (edge.position.saturating_add(1), Some(edge), None);
            let start = index + 1;
            (start, (start + crate::ITEM_LIMIT).min(spans.len()))
        }
    };
    let selected = &spans[start..end];
    let range = page_range(stored, selected, start > 0, end < spans.len(), empty);
    render_page(
        stored,
        range,
        selected,
        live,
        workspace,
        coverage(last),
        |span| {
            let first = facts.partition_point(|fact| fact.cursor.position < span.start.position);
            let end = facts.partition_point(|fact| fact.cursor.position <= span.end.position);
            Ok(&facts[first..end])
        },
    )
}

fn coverage(last: Option<u64>) -> StatsCoverage {
    if last.is_some() {
        StatsCoverage::Loaded
    } else {
        StatsCoverage::Complete
    }
}
fn page_range(
    stored: StoredTurn<'_>,
    spans: &[Span],
    before: bool,
    after: bool,
    empty: (u64, Option<ItemCursor>, Option<ItemCursor>),
) -> TimelineRange {
    let (start, end, before, after) = match (spans.first(), spans.last()) {
        (Some(first), Some(last)) => (
            first.start.position,
            last.end.position.saturating_add(1),
            before.then_some(first.start),
            after.then_some(last.end),
        ),
        _ => (empty.0, empty.0, empty.1, empty.2),
    };
    TimelineRange {
        session_id: stored.session,
        turn_id: stored.turn,
        start,
        end,
        before,
        after,
    }
}
fn render_page<F: AsRef<[Fact]>>(
    stored: StoredTurn<'_>,
    range: TimelineRange,
    spans: &[Span],
    live: &[Fact],
    workspace: (ProjectId, &Path),
    coverage: StatsCoverage,
    mut facts: impl FnMut(&Span) -> Result<F>,
) -> Result<SelectedTimeline> {
    let mut budget = crate::PAGE_BYTES;
    let mut rows = Vec::with_capacity(spans.len());
    for (index, span) in spans.iter().enumerate() {
        if !span.direct {
            rows.push(group_row(span, facts(span)?.as_ref(), workspace, coverage));
            continue;
        }
        let mut allocation = (budget / (spans.len() - index)).min(crate::MESSAGE_TEXT_BYTES);
        let allotted = allocation;
        let item = if live
            .iter()
            .any(|fact| fact.cursor.item_id == span.start.item_id)
        {
            turn_reads::SelectedItem::Temporary(span.start)
        } else {
            let item = turn_reads::overviews(
                stored.db,
                stored.session,
                stored.turn,
                span.start.position,
                span.start.position + 1,
                &mut allocation,
            )?
            .into_iter()
            .next()
            .ok_or(AppError::NotFound)?;
            turn_reads::SelectedItem::Stored(Box::new(item))
        };
        budget -= allotted - allocation;
        rows.push(SelectedRow::Item(item));
    }
    Ok(SelectedTimeline { range, rows })
}

pub(super) fn select_group_items(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: ItemPosition,
    group: ItemGroup,
    last: Option<u64>,
    live: &[Fact],
) -> Result<turn_reads::SelectedPage> {
    let stored = StoredTurn::new(c, session, turn, last);
    let window = TurnWindow::new(stored, live)?;
    let start = window.find(group.start)?;
    let end = window.find(group.end)?;
    if start.direct || end.direct {
        return Err(AppError::NotFound.into());
    }
    let lower = start.cursor.position;
    let upper = end.cursor.position;
    if upper < lower
        || (lower > 0
            && window
                .first(0, lower - 1, true)?
                .is_some_and(|previous| !previous.direct))
        || window.has_direct(lower, upper)?
    {
        return Err(AppError::Conflict.into());
    }
    // Stored members are selected by SQL visibility; only live members in this
    // (possibly older, shorter) group belong in the temporary candidate set.
    let temporary = window
        .tail(lower, upper)
        .iter()
        .map(|fact| fact.cursor)
        .collect::<Vec<_>>();
    let upper = group
        .end
        .position
        .checked_add(1)
        .ok_or(AppError::Conflict)?;
    let page = turn_reads::select_items(
        c,
        session,
        turn,
        position.clone(),
        last,
        &temporary,
        Some((lower, upper)),
    )?;
    Ok(clip_group_page(page, position, lower, upper))
}

#[cfg(test)]
fn select_group_items_exact(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: ItemPosition,
    group: ItemGroup,
    last: Option<u64>,
    live: &[Fact],
) -> Result<turn_reads::SelectedPage> {
    let facts = facts(c, session, turn, last, live)?;
    let start = facts
        .iter()
        .position(|f| f.cursor == group.start && !f.direct)
        .ok_or(AppError::NotFound)?;
    let end = facts
        .iter()
        .position(|f| f.cursor == group.end && !f.direct)
        .ok_or(AppError::NotFound)?;
    if end < start
        || (start > 0 && !facts[start - 1].direct)
        || facts[start..=end].iter().any(|f| f.direct)
    {
        return Err(AppError::Conflict.into());
    }
    let members = &facts[start..=end];
    let pivot = |cursor| {
        members
            .iter()
            .position(|fact| fact.cursor == cursor)
            .ok_or(AppError::NotFound)
    };
    let limit = crate::ITEM_LIMIT;
    let (start, end) = match position {
        ItemPosition::Latest => (members.len().saturating_sub(limit), members.len()),
        ItemPosition::Before { cursor } => {
            let end = pivot(cursor)?;
            (end.saturating_sub(limit), end)
        }
        ItemPosition::Anchor { cursor } => {
            let start = pivot(cursor)?;
            (start, (start + limit).min(members.len()))
        }
        ItemPosition::After { cursor } => {
            let start = pivot(cursor)? + 1;
            (start, (start + limit).min(members.len()))
        }
    };
    let selected = &members[start..end];
    let keys = selected
        .iter()
        .map(|fact| {
            // A confirmed identity wins even if the stored body is no longer in the timeline.
            let stored: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
                    [fact.cursor.item_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(db)?;
            Ok((fact.cursor, stored))
        })
        .collect::<Result<Vec<_>>>()?;
    let before = selected
        .first()
        .filter(|_| start > 0)
        .map(|fact| fact.cursor);
    let after = selected
        .last()
        .filter(|_| end < members.len())
        .map(|fact| fact.cursor);
    let page = turn_reads::project_item_page(c, session, turn, keys, before, after)?;
    let upper = group
        .end
        .position
        .checked_add(1)
        .ok_or(AppError::Conflict)?;
    Ok(clip_group_page(page, position, group.start.position, upper))
}

fn clip_group_page(
    mut page: turn_reads::SelectedPage,
    position: ItemPosition,
    lower: u64,
    upper: u64,
) -> turn_reads::SelectedPage {
    if page.items.is_empty() {
        let boundary = match &position {
            ItemPosition::Before { cursor } => cursor.position,
            ItemPosition::After { cursor } => cursor.position.saturating_add(1),
            ItemPosition::Anchor { cursor } => cursor.position,
            ItemPosition::Latest => upper,
        }
        .clamp(lower, upper);
        page.range.start = boundary;
        page.range.end = boundary;
        match position {
            ItemPosition::Before { cursor } => page.range.after = Some(cursor),
            ItemPosition::After { cursor } => page.range.before = Some(cursor),
            _ => {}
        }
        return page;
    }
    page.range.start = match &position {
        ItemPosition::After { cursor } => cursor.position.saturating_add(1).max(lower),
        ItemPosition::Anchor { cursor } => cursor.position,
        _ if page.range.before.is_none() => lower,
        _ => page.range.start,
    };
    page.range.end = match &position {
        ItemPosition::Before { cursor } => cursor.position.min(upper),
        _ if page.range.after.is_none() => upper,
        _ => page.range.end,
    };
    page
}

#[cfg(test)]
pub(super) fn page(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: ItemPosition,
    last: Option<u64>,
    live: Live<'_>,
    workspace: (ProjectId, &Path),
) -> Result<crate::TimelinePage> {
    let selected = select_page(c, session, turn, position, last, live.facts, workspace)?;
    let rows = selected
        .rows
        .into_iter()
        .map(|row| match row {
            SelectedRow::Group {
                start,
                end,
                item_count,
                stats,
                active,
                tool_preview,
                failed,
            } => Ok(TimelineRow::Group {
                start,
                end,
                item_count,
                stats,
                active,
                tool_preview,
                failed,
            }),
            SelectedRow::Item(item) => {
                let item = match item {
                    turn_reads::SelectedItem::Stored(item) => *item,
                    turn_reads::SelectedItem::Temporary(cursor) => live
                        .items
                        .iter()
                        .find(|item| item.id == cursor.item_id)
                        .ok_or(AppError::Conflict)?
                        .clone(),
                };
                Ok(TimelineRow::Item { item })
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::TimelinePage {
        range: selected.range,
        rows,
    })
}
#[cfg(test)]
pub(super) fn group_items(
    c: &Connection,
    session: SessionId,
    turn: TurnId,
    position: ItemPosition,
    group: ItemGroup,
    last: Option<u64>,
    live: Live<'_>,
) -> Result<crate::ItemPage> {
    let selected = select_group_items(c, session, turn, position, group, last, live.facts)?;
    let items = selected
        .items
        .into_iter()
        .map(|item| match item {
            turn_reads::SelectedItem::Stored(item) => Ok(*item),
            turn_reads::SelectedItem::Temporary(cursor) => live
                .items
                .iter()
                .find(|item| item.id == cursor.item_id)
                .cloned()
                .ok_or_else(|| AppError::Conflict.into()),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::ItemPage {
        range: selected.range,
        items,
    })
}

#[cfg(test)]
#[path = "timeline"]
mod tests {
    #[path = "bounded_tests.rs"]
    mod bounded_tests;
    use super::*;
    use ash_core::{
        ItemBody, ItemId, MessageContent, MessageSource, ToolCallId, ToolPreview, ToolProgress,
    };
    use rusqlite::params;
    fn fixture() -> (Connection, SessionId, TurnId) {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE turns(id TEXT PRIMARY KEY,session_id TEXT); CREATE TABLE items(id TEXT PRIMARY KEY,session_id TEXT,turn_id TEXT,position INTEGER,body TEXT,kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) VIRTUAL, UNIQUE(turn_id,position), UNIQUE(id,turn_id,session_id), UNIQUE(id,session_id)); CREATE TABLE item_images(item_id TEXT,content_index INTEGER,data BLOB, PRIMARY KEY(item_id,content_index));").unwrap();
        let session = SessionId::new();
        let turn = TurnId::new();
        c.execute(
            "INSERT INTO turns VALUES(?1,?2)",
            params![turn.to_string(), session.to_string()],
        )
        .unwrap();
        (c, session, turn)
    }
    fn put(c: &Connection, s: SessionId, t: TurnId, pos: u64, body: ItemBody) -> ItemCursor {
        let item = ItemId::new();
        c.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,?4,?5)",
            params![
                item.to_string(),
                s.to_string(),
                t.to_string(),
                pos as i64,
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
        ItemCursor {
            turn_id: t,
            item_id: item,
            position: pos,
        }
    }
    fn message(source: MessageSource, text: &str, mode: Option<InputMode>) -> ItemBody {
        ItemBody::Message {
            source,
            content: vec![MessageContent::Text { text: text.into() }],
            submission: mode.map(|original_mode| ash_core::Submission {
                original_branch_id: ash_core::BranchId::new(),
                original_mode,
                queue_order: ash_core::QueueOrder(1),
                created_at: "now".into(),
            }),
            reply_to: None,
        }
    }
    fn reasoning() -> ItemBody {
        ItemBody::Reasoning {
            text: "reasoning".into(),
            elapsed_seconds: 0,
        }
    }
    #[test]
    fn groups_complete_visible_steps_across_private_gaps_and_classifies_submissions() {
        let (c, s, t) = fixture();
        put(
            &c,
            s,
            t,
            0,
            message(MessageSource::User, "hello", Some(InputMode::Followup)),
        );
        let mut group_start = None;
        let mut group_end = None;
        for i in 1..=105 {
            let cursor = put(&c, s, t, i * 2, reasoning());
            group_start.get_or_insert(cursor);
            group_end = Some(cursor);
            put(&c, s, t, i * 2 + 1, ItemBody::ContinuationReset);
        }
        let followup = put(
            &c,
            s,
            t,
            212,
            message(MessageSource::User, "steer", Some(InputMode::Followup)),
        );
        put(
            &c,
            s,
            t,
            213,
            message(MessageSource::User, "inject", Some(InputMode::Inject)),
        );
        put(&c, s, t, 214, message(MessageSource::Assistant, "  ", None));
        let answer = put(
            &c,
            s,
            t,
            215,
            message(MessageSource::Assistant, "answer", None),
        );
        let page = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert_eq!(page.rows.len(), 5);
        assert!(
            matches!(&page.rows[1],TimelineRow::Group {start,end,item_count:105,..} if Some(*start)==group_start && Some(*end)==group_end)
        );
        assert!(matches!(&page.rows[2],TimelineRow::Item {item} if item.id==followup.item_id));
        assert!(matches!(
            &page.rows[3],
            TimelineRow::Group { item_count: 1, .. }
        ));
        assert!(matches!(&page.rows[4],TimelineRow::Item {item} if item.id==answer.item_id));
        let group = ItemGroup {
            start: group_start.unwrap(),
            end: group_end.unwrap(),
        };
        let last = group_items(
            &c,
            s,
            t,
            ItemPosition::Latest,
            group.clone(),
            None,
            Live {
                items: &[],
                facts: &[],
            },
        )
        .unwrap();
        assert_eq!(last.items.len(), 50);
        assert_eq!(last.range.end, group.end.position + 1);
        let cursor = last.range.before.unwrap();
        let earlier = group_items(
            &c,
            s,
            t,
            ItemPosition::Before { cursor },
            group.clone(),
            None,
            Live {
                items: &[],
                facts: &[],
            },
        )
        .unwrap();
        assert_eq!(earlier.range.end, cursor.position);
        let after = group_items(
            &c,
            s,
            t,
            ItemPosition::After {
                cursor: earlier.range.after.unwrap(),
            },
            group.clone(),
            None,
            Live {
                items: &[],
                facts: &[],
            },
        )
        .unwrap();
        assert_eq!(after.range.start, earlier.range.after.unwrap().position + 1);
        assert!(group_items(
            &c,
            s,
            t,
            ItemPosition::Latest,
            ItemGroup {
                start: group.start,
                end: followup
            },
            None,
            Live {
                items: &[],
                facts: &[]
            }
        )
        .is_err());
        assert!(group_items(
            &c,
            s,
            t,
            ItemPosition::Latest,
            group,
            Some(100),
            Live {
                items: &[],
                facts: &[]
            }
        )
        .is_err());
    }
    #[test]
    fn timeline_pages_rows_without_splitting_groups_and_accepts_tail_prefix() {
        let (c, s, t) = fixture();
        put(
            &c,
            s,
            t,
            0,
            message(MessageSource::User, "initial", Some(InputMode::Followup)),
        );
        for pos in 1..=60 {
            put(
                &c,
                s,
                t,
                pos,
                message(MessageSource::Assistant, "text", None),
            );
        }
        let group_start = put(&c, s, t, 61, reasoning());
        let prefix_end = put(&c, s, t, 62, reasoning());
        let group_end = put(&c, s, t, 63, reasoning());
        let latest = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert_eq!(latest.rows.len(), crate::ITEM_LIMIT);
        assert!(matches!(
            latest.rows.last(),
            Some(TimelineRow::Group { item_count: 3, .. })
        ));
        let before = latest.range.before.unwrap();
        let earlier = page(
            &c,
            s,
            t,
            ItemPosition::Before { cursor: before },
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert_eq!(earlier.rows.len(), 12);
        let empty = page(
            &c,
            s,
            t,
            ItemPosition::After {
                cursor: group_start,
            },
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(
            (empty.range.start, empty.range.end),
            (group_end.position + 1, group_end.position + 1)
        );
        assert_eq!(empty.range.before, Some(group_end));
        assert!(empty.range.after.is_none());
        let initial_cursor = match &earlier.rows[0] {
            TimelineRow::Item { item } => ItemCursor {
                turn_id: t,
                item_id: item.id,
                position: item.position,
            },
            _ => panic!("initial row"),
        };
        let empty_before = page(
            &c,
            s,
            t,
            ItemPosition::Before {
                cursor: initial_cursor,
            },
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(empty_before.rows.is_empty());
        assert_eq!(
            (empty_before.range.start, empty_before.range.end),
            (initial_cursor.position, initial_cursor.position)
        );
        assert_eq!(empty_before.range.after, Some(initial_cursor));
        assert!(empty_before.range.before.is_none());
        let prefix = group_items(
            &c,
            s,
            t,
            ItemPosition::Latest,
            ItemGroup {
                start: group_start,
                end: prefix_end,
            },
            None,
            Live {
                items: &[],
                facts: &[],
            },
        )
        .unwrap();
        assert_eq!(prefix.items.len(), 2);
        assert_eq!(prefix.range.end, 63);
    }

    #[test]
    fn empty_before_from_inside_first_group_uses_group_start() {
        let (c, s, t) = fixture();
        let start = put(&c, s, t, 0, reasoning());
        let inner = put(&c, s, t, 1, reasoning());
        let result = page(
            &c,
            s,
            t,
            ItemPosition::Before { cursor: inner },
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(result.rows.is_empty());
        assert_eq!(
            (result.range.start, result.range.end),
            (start.position, start.position)
        );
        assert_eq!(result.range.after, Some(start));
        assert_eq!(result.range.before, None);
    }
    #[test]
    fn position_zero_is_initial_only_for_a_submission() {
        let (c, s, t) = fixture();
        put(
            &c,
            s,
            t,
            0,
            ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Image {
                    media_type: "image/png".into(),
                    data: Default::default(),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            },
        );
        let result = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(matches!(
            &result.rows[..],
            [TimelineRow::Group { item_count: 1, .. }]
        ));
    }
    #[test]
    fn visibility_groups_images_agent_reports_and_failures() {
        let (c, s, t) = fixture();
        put(
            &c,
            s,
            t,
            0,
            message(MessageSource::User, "initial", Some(InputMode::Followup)),
        );
        let image = put(
            &c,
            s,
            t,
            1,
            ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Image {
                    media_type: "image/png".into(),
                    data: Default::default(),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            },
        );
        put(
            &c,
            s,
            t,
            2,
            ItemBody::Reasoning {
                text: " \n".into(),
                elapsed_seconds: 0,
            },
        );
        put(
            &c,
            s,
            t,
            3,
            ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "bash".into(),
                preview: Default::default(),
                progress: ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Err("failed".into()),
                },
            },
        );
        let report = put(
            &c,
            s,
            t,
            4,
            message(
                MessageSource::Agent {
                    source: ash_core::Reference::Turn {
                        target: ash_core::TurnRef {
                            session_id: s,
                            turn_id: t,
                        },
                    },
                },
                "agent report",
                None,
            ),
        );
        let page = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(
            matches!(&page.rows[..], [TimelineRow::Item {..}, TimelineRow::Group {start,end,item_count:3,failed:true,..}] if start.item_id==image.item_id && end.item_id==report.item_id)
        );
    }

    #[test]
    fn active_group_tool_names_the_current_command_without_its_input() {
        let (c, s, t) = fixture();
        put(
            &c,
            s,
            t,
            0,
            ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "bash".into(),
                preview: Box::new(ToolPreview {
                    description: "cargo test".into(),
                    ..Default::default()
                }),
                progress: ToolProgress::Running {
                    input: serde_json::json!({"private":"secret"}),
                },
            },
        );
        let result = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(matches!(
            &result.rows[..],
            [TimelineRow::Group { active: true, tool_preview: Some(tool), .. }]
                if tool.name == "bash" && tool.description == "cargo test" && tool.phase == crate::ItemPhase::Running
        ));
        let json = serde_json::to_string(&result).unwrap();
        assert!(!json.contains("secret"));
    }

    #[test]
    fn tool_preview_uses_latest_position_not_fact_order() {
        let t = TurnId::new();
        let fact = |position, name: &str, phase| Fact {
            cursor: ItemCursor {
                turn_id: t,
                item_id: ItemId::new(),
                position,
            },
            direct: false,
            active: true,
            failed: false,
            tool: None,
            tool_preview: Some(crate::GroupToolPreview {
                name: name.into(),
                description: String::new(),
                phase,
            }),
        };
        let latest = fact(9, "latest", crate::ItemPhase::Preparing);
        let earlier = fact(3, "earlier", crate::ItemPhase::Running);
        let span = Span {
            start: earlier.cursor,
            end: latest.cursor,
            direct: false,
        };
        let selected = group_row(
            &span,
            &[latest, earlier],
            (ProjectId::new(), Path::new("/workspace")),
            StatsCoverage::Complete,
        );
        assert!(
            matches!(selected, SelectedRow::Group { tool_preview: Some(tool), .. } if tool.name == "latest" && tool.phase == crate::ItemPhase::Preparing)
        );
    }

    #[test]
    fn group_previews_latest_tool_even_when_an_earlier_tool_is_active() {
        let (c, s, t) = fixture();
        let tool = |name: &str, progress| ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: name.into(),
            preview: Box::new(ToolPreview {
                description: format!("{name} argument"),
                ..Default::default()
            }),
            progress,
        };
        let running = tool(
            "running",
            ToolProgress::Running {
                input: serde_json::json!({}),
            },
        );
        let finished = |name: &str| {
            tool(
                name,
                ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Ok(ash_core::ToolOutput::from("ok")),
                },
            )
        };
        put(&c, s, t, 1, finished("first"));
        put(&c, s, t, 2, running.clone());
        put(&c, s, t, 3, finished("last"));
        let read = |last| {
            page(
                &c,
                s,
                t,
                ItemPosition::Latest,
                last,
                Live {
                    items: &[],
                    facts: &[],
                },
                (ProjectId::new(), Path::new("/workspace")),
            )
            .unwrap()
        };
        assert!(
            matches!(&read(None).rows[..], [TimelineRow::Group { active: true, tool_preview: Some(p), .. }] if p.name == "last" && p.phase == crate::ItemPhase::Finished)
        );
        assert!(
            matches!(&read(Some(1)).rows[..], [TimelineRow::Group { active: false, tool_preview: Some(p), .. }] if p.name == "first" && p.phase == crate::ItemPhase::Finished)
        );
        let live = from_body(
            ItemCursor {
                turn_id: t,
                item_id: ItemId::new(),
                position: 4,
            },
            &running,
            false,
        )
        .unwrap();
        assert!(
            live.active,
            "tool activity follows progress, not part bookkeeping"
        );
        assert_eq!(live.tool_preview.unwrap().phase, crate::ItemPhase::Running);
    }

    #[test]
    fn group_with_only_finished_tools_shows_latest_result() {
        let (c, s, t) = fixture();
        for (position, result) in [
            (1, Ok(ash_core::ToolOutput::from("ok"))),
            (2, Err("failed".into())),
        ] {
            put(
                &c,
                s,
                t,
                position,
                ItemBody::Tool {
                    call_id: ToolCallId::new(),
                    name: format!("tool{position}"),
                    preview: Box::new(ToolPreview {
                        description: "x".repeat(300),
                        ..Default::default()
                    }),
                    progress: ToolProgress::Finished {
                        input: serde_json::json!({}),
                        result,
                    },
                },
            );
        }
        let result = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(
            matches!(&result.rows[..], [TimelineRow::Group { active: false, failed: true, tool_preview: Some(p), .. }] if p.name == "tool2" && p.phase == crate::ItemPhase::Failed && p.description.len() == crate::preview::PREVIEW_CHARS)
        );
    }

    #[test]
    fn tool_facts_do_not_expose_inputs_and_paths_are_normalized() {
        let (c, s, t) = fixture();
        for (pos, path) in [(1, "src/a"), (2, "src/../src/a")] {
            put(
                &c,
                s,
                t,
                pos,
                ItemBody::Tool {
                    call_id: ToolCallId::new(),
                    name: "edit".into(),
                    preview: Box::new(ToolPreview {
                        resource: Some(ToolResource::Edit { path: path.into() }),
                        ..Default::default()
                    }),
                    progress: ToolProgress::Finished {
                        input: serde_json::json!({"secret":"private-input"}),
                        result: Ok(ash_core::ToolOutput::from("private-output")),
                    },
                },
            );
        }
        let page = page(
            &c,
            s,
            t,
            ItemPosition::Latest,
            None,
            Live {
                items: &[],
                facts: &[],
            },
            (ProjectId::new(), Path::new("/workspace")),
        )
        .unwrap();
        assert!(
            matches!(&page.rows[0],TimelineRow::Group {stats,..} if stats.tool_calls==2 && stats.edited_files==Some(1))
        );
        let json = serde_json::to_string(&page).unwrap();
        assert!(!json.contains("private-input") && !json.contains("private-output"));
    }
}
