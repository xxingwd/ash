//! Execution-local engine parts, published as bounded Item facts.
use ash_agent::{engine::PartChange, parts};
use ash_core::{
    AppError, AshError, ItemBody, ItemId, ItemSummary, MessageContent, Part, PartBody, PartId,
    ToolProgress, TurnId,
};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ActiveChange {
    Upsert(Box<crate::ItemOverview>),
    Remove(Vec<ItemId>),
    RefreshDetail {
        item_id: ItemId,
    },
    Detail {
        item_id: ItemId,
        operation: crate::ItemDetailOperation,
    },
}
#[derive(Default)]
pub(crate) struct ActiveParts {
    pub parts: Vec<Part>,
    pub start_position: u64,
    output: HashSet<PartId>,
    states: HashMap<PartId, PartState>,
    pending: Vec<Pending>,
    pub bytes: usize,
    pub pending_bytes: usize,
    #[cfg(test)]
    pub projection_count: std::sync::atomic::AtomicUsize,
    timeline: Vec<crate::storage::timeline::Fact>,
}
#[derive(Default)]
struct PartState {
    ended: bool,
    bytes: usize,
    offset: Option<u64>,
}
enum Pending {
    Changed(PartId),
    Removed(Vec<ItemId>),
    RefreshDetail(ItemId),
    Detail {
        item_id: ItemId,
        operation: crate::ItemDetailOperation,
    },
}
fn item_id(id: PartId) -> ItemId {
    ItemId::from(uuid::Uuid::from(id))
}
fn public_part(part: &Part) -> bool {
    !part.body.is_internal() && !matches!(part.body, PartBody::Received { .. })
}
fn item_count(part: &Part) -> u64 {
    match &part.body {
        PartBody::Received { input_ids } => input_ids.len() as u64,
        _ => 1,
    }
}
impl ActiveParts {
    pub fn has_output(&self) -> bool {
        !self.output.is_empty()
    }
    pub fn is_active(&self, part: &Part) -> bool {
        match part.body.output() {
            Some(ItemBody::Reasoning { .. }) => {
                !self.states.get(&part.id).is_some_and(|state| state.ended)
            }
            Some(ItemBody::Tool { progress, .. }) => {
                !matches!(progress, ToolProgress::Finished { .. })
            }
            Some(ItemBody::Summary { progress }) => matches!(progress, ItemSummary::Running { .. }),
            _ => false,
        }
    }
    pub fn view(&self, part: &Part, turn_id: TurnId) -> Option<crate::ItemOverview> {
        let position = self
            .parts
            .iter()
            .position(|candidate| candidate.id == part.id)?;
        let position =
            self.start_position + self.parts[..position].iter().map(item_count).sum::<u64>();
        self.view_at(part, turn_id, position)
    }
    fn view_at(&self, part: &Part, turn_id: TurnId, position: u64) -> Option<crate::ItemOverview> {
        #[cfg(test)]
        self.projection_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bounded = |s: &str| s.chars().take(crate::PREVIEW_CHARS).collect::<String>();
        let body = match part.body.output()? {
            ItemBody::Message { content, .. } => match content.as_slice() {
                [MessageContent::Text { text }] => {
                    let mut end = text.len().min(crate::MESSAGE_TEXT_BYTES);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    let truncated = end < text.len();
                    crate::ItemPreview::Message {
                        source: crate::MessageSourcePreview::Assistant,
                        content: vec![crate::MessageContentView::Text {
                            text: text[..end].to_owned(),
                            truncated,
                        }],
                        submission: None,
                        reply_to: None,
                        has_detail: truncated,
                    }
                }
                [MessageContent::Image {
                    media_type, alt, ..
                }] => crate::ItemPreview::Message {
                    source: crate::MessageSourcePreview::Assistant,
                    content: vec![crate::MessageContentView::Image {
                        content_index: 0,
                        media_type: bounded(media_type),
                        alt: alt.as_deref().map(bounded),
                    }],
                    submission: None,
                    reply_to: None,
                    has_detail: true,
                },
                _ => return None,
            },
            ItemBody::Reasoning {
                text,
                elapsed_seconds,
            } => crate::ItemPreview::Reasoning {
                text: bounded(text),
                elapsed_seconds: *elapsed_seconds,
                finished: !self.is_active(part),
            },
            ItemBody::Tool {
                call_id,
                name,
                preview,
                progress,
            } => {
                let phase = crate::ItemPhase::tool(progress);
                crate::ItemPreview::Tool {
                    call_id: call_id.clone(),
                    name: bounded(name),
                    phase,
                    description: preview
                        .description
                        .chars()
                        .take(crate::preview::PREVIEW_CHARS)
                        .collect(),
                    resource: preview.as_ref().clone().bounded().resource,
                    waiting_for_agent: phase == crate::ItemPhase::Running
                        && preview.waiting_for_agent,
                }
            }
            ItemBody::Context { update } => crate::ItemPreview::Context {
                text: bounded(&update.text),
            },
            ItemBody::Summary { progress } => {
                let text = match progress {
                    ItemSummary::Finished { text, .. } => text.as_str(),
                    ItemSummary::Failed { error, .. } => error.as_str(),
                    _ => "",
                };
                let phase = crate::ItemPhase::summary(progress);
                crate::ItemPreview::Summary {
                    phase,
                    text: bounded(text),
                }
            }
            ItemBody::ContextBaseline { .. }
            | ItemBody::ResponseEnd { .. }
            | ItemBody::ContinuationReset => return None,
        };
        Some(crate::ItemOverview {
            id: item_id(part.id),
            turn_id,
            position,
            durability: crate::ItemDurability::Temporary,
            body,
        })
    }
    /// Read an execution-local detail only after a matching detail lease is established.
    pub fn detail(
        &self,
        part: &Part,
        turn_id: TurnId,
    ) -> Result<Option<crate::ItemDetail>, AshError> {
        let Some(index) = self
            .parts
            .iter()
            .position(|candidate| candidate.id == part.id)
        else {
            return Ok(None);
        };
        let Some(output) = part.body.output() else {
            return Ok(None);
        };
        let body = match output {
            ItemBody::Message { content, .. } => match content.as_slice() {
                [MessageContent::Text { text }] => crate::ItemDetailBody::Message {
                    source: ash_core::MessageSource::Assistant,
                    content: vec![crate::MessageContentView::Text {
                        text: text.clone(),
                        truncated: false,
                    }],
                    submission: None,
                    reply_to: None,
                },
                [MessageContent::Image {
                    media_type, alt, ..
                }] => crate::ItemDetailBody::Message {
                    source: ash_core::MessageSource::Assistant,
                    content: vec![crate::MessageContentView::Image {
                        content_index: 0,
                        media_type: media_type.clone(),
                        alt: alt.clone(),
                    }],
                    submission: None,
                    reply_to: None,
                },
                _ => return Ok(None),
            },
            ItemBody::Reasoning {
                text,
                elapsed_seconds,
            } => crate::ItemDetailBody::Reasoning {
                text: text.clone(),
                elapsed_seconds: *elapsed_seconds,
            },
            ItemBody::Tool {
                call_id,
                name,
                progress,
                ..
            } => {
                let (input, result) = match progress {
                    ToolProgress::Preparing { .. } => (None, None),
                    ToolProgress::Running { input } => (Some(input.clone()), None),
                    ToolProgress::Finished { input, result } => (
                        Some(input.clone()),
                        Some(
                            serde_json::to_value(crate::tool_result::metadata(result))
                                .map_err(|e| AshError::Storage(e.into()))?,
                        ),
                    ),
                };
                crate::ItemDetailBody::Tool {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    input,
                    result,
                }
            }
            ItemBody::Context { update } => crate::ItemDetailBody::Context {
                update: update.update.clone(),
            },
            ItemBody::Summary { progress } => crate::ItemDetailBody::Summary {
                progress: progress.clone(),
            },
            _ => return Ok(None),
        };
        let detail = crate::ItemDetail {
            id: item_id(part.id),
            turn_id,
            position: self.start_position + self.parts[..index].iter().map(item_count).sum::<u64>(),
            durability: crate::ItemDurability::Temporary,
            body,
        };
        crate::storage::check_detail_size(&detail)?;
        Ok(Some(detail))
    }
    pub fn stage(&mut self, values: &[Part], observed: bool) -> Result<(), AshError> {
        parts::validate_stage_order(&self.parts, values)?;
        for part in values {
            self.validate(part)?;
        }
        let ids: HashSet<_> = values.iter().map(|part| part.id).collect();
        for (index, old) in self.parts.iter().enumerate() {
            if matches!(old.body, PartBody::Received { .. })
                && !ids.contains(&old.id)
                && self.parts[index + 1..]
                    .iter()
                    .any(|part| ids.contains(&part.id))
            {
                return Err(AppError::Conflict.into());
            }
        }
        let removed = self
            .parts
            .iter()
            .filter(|part| !ids.contains(&part.id) && public_part(part))
            .map(|part| item_id(part.id))
            .collect::<Vec<_>>();
        self.parts.retain(|part| ids.contains(&part.id));
        self.output.retain(|id| ids.contains(id));
        self.states.retain(|id, _| ids.contains(id));
        self.bytes = self.states.values().map(|state| state.bytes).sum();
        if observed && !removed.is_empty() {
            self.pending.push(Pending::Removed(removed));
        }
        for part in values {
            self.put(part.clone(), observed)?;
        }
        Ok(())
    }
    pub fn apply(&mut self, change: PartChange, observed: bool) -> Result<(), AshError> {
        match change {
            PartChange::Clear => {
                self.clear(observed);
                Ok(())
            }
            PartChange::Put(part) => self.put(*part, observed),
            PartChange::Append { part_id, text } => {
                let state = self.states.get(&part_id).ok_or(AppError::Conflict)?;
                if state.ended {
                    return Err(AppError::Conflict.into());
                }
                let offset = state.offset.ok_or(AppError::Conflict)?;
                let part = self
                    .parts
                    .iter_mut()
                    .find(|part| part.id == part_id)
                    .ok_or(AppError::Conflict)?;
                let growth = text.len();
                let reasoning = matches!(part.body.output(), Some(ItemBody::Reasoning { .. }));
                match part.body.output_mut() {
                    Some(ItemBody::Message { content, .. }) => match content.as_mut_slice() {
                        [MessageContent::Text { text: current }] => current.push_str(&text),
                        _ => return Err(AppError::Conflict.into()),
                    },
                    Some(ItemBody::Reasoning { text: current, .. }) => current.push_str(&text),
                    _ => return Err(AppError::Conflict.into()),
                }
                if !reasoning && !text.trim().is_empty() {
                    self.output.insert(part_id);
                }
                if let Some(state) = self.states.get_mut(&part_id) {
                    state.bytes = state.bytes.saturating_add(growth);
                    state.offset = Some(offset.saturating_add(text.encode_utf16().count() as u64));
                }
                self.bytes = self.bytes.saturating_add(growth);
                if observed {
                    self.mark(part_id);
                    let already_refreshing = self.pending.iter().any(|pending| matches!(pending, Pending::RefreshDetail(id) if *id == item_id(part_id)));
                    if already_refreshing {
                        return Ok(());
                    }
                    let operation = if reasoning {
                        crate::ItemDetailOperation::ReasoningAppend {
                            utf16_offset: offset,
                            text,
                        }
                    } else {
                        crate::ItemDetailOperation::TextAppend {
                            content_index: 0,
                            utf16_offset: offset,
                            text,
                        }
                    };
                    self.pending_bytes = self.pending_bytes.saturating_add(growth);
                    match (self.pending.last_mut(), &operation) {
                        (
                            Some(Pending::Detail {
                                item_id: old,
                                operation:
                                    crate::ItemDetailOperation::TextAppend { text: buffer, .. },
                            }),
                            crate::ItemDetailOperation::TextAppend { text, .. },
                        ) if *old == item_id(part_id) => buffer.push_str(text),
                        (
                            Some(Pending::Detail {
                                item_id: old,
                                operation:
                                    crate::ItemDetailOperation::ReasoningAppend { text: buffer, .. },
                            }),
                            crate::ItemDetailOperation::ReasoningAppend { text, .. },
                        ) if *old == item_id(part_id) => buffer.push_str(text),
                        _ => self.pending.push(Pending::Detail {
                            item_id: item_id(part_id),
                            operation,
                        }),
                    }
                }
                Ok(())
            }
            PartChange::FinishReasoning {
                part_id,
                elapsed_seconds,
            } => {
                let state = self.states.get_mut(&part_id).ok_or(AppError::Conflict)?;
                if state.ended {
                    return Err(AppError::Conflict.into());
                }
                let part = self
                    .parts
                    .iter_mut()
                    .find(|part| part.id == part_id)
                    .ok_or(AppError::Conflict)?;
                let Some(ItemBody::Reasoning {
                    elapsed_seconds: elapsed,
                    ..
                }) = part.body.output_mut()
                else {
                    return Err(AppError::Conflict.into());
                };
                *elapsed = elapsed_seconds;
                state.ended = true;
                if observed {
                    self.mark(part_id);
                    self.pending.push(Pending::RefreshDetail(item_id(part_id)));
                }
                Ok(())
            }
        }
    }
    fn validate(&self, part: &Part) -> Result<(), AshError> {
        if !part.is_valid() {
            return Err(AppError::Conflict.into());
        }
        if let Some(old) = self.parts.iter().find(|old| old.id == part.id) {
            if matches!(old.body, PartBody::Received { .. }) && old.body != part.body {
                return Err(AppError::Conflict.into());
            }
            parts::validate_part_update(
                old,
                part,
                self.states.get(&part.id).is_some_and(|state| state.ended),
            )?;
        }
        Ok(())
    }
    pub fn put(&mut self, part: Part, observed: bool) -> Result<(), AshError> {
        self.validate(&part)?;
        let index = self.parts.iter().position(|old| old.id == part.id);
        let changed = index.is_none_or(|i| self.parts[i].body != part.body);
        let id = part.id;
        let public = public_part(&part);
        let output = match part.body.output() {
            Some(ItemBody::Message { content, .. }) => match content.as_slice() {
                [MessageContent::Text { text }] => !text.trim().is_empty(),
                [MessageContent::Image { .. }] => true,
                _ => false,
            },
            Some(ItemBody::Tool { .. }) => true,
            _ => false,
        };
        if output {
            self.output.insert(id);
        } else {
            self.output.remove(&id);
        }
        let ended = matches!(
            part.body.output(),
            Some(ItemBody::Tool {
                progress: ToolProgress::Finished { .. },
                ..
            })
        );
        let size = part.byte_len();
        let state = self.states.entry(id).or_default();
        self.bytes = self.bytes.saturating_sub(state.bytes).saturating_add(size);
        state.bytes = size;
        state.offset = match part.body.output() {
            Some(ItemBody::Message { content, .. }) => match content.as_slice() {
                [MessageContent::Text { text }] => Some(text.encode_utf16().count() as u64),
                _ => None,
            },
            Some(ItemBody::Reasoning { text, .. }) => Some(text.encode_utf16().count() as u64),
            _ => None,
        };
        state.ended |= ended;
        match index {
            Some(i) => self.parts[i] = part,
            None => self.parts.push(part),
        }
        if observed && changed && public {
            self.mark(id);
            if !self.pending.iter().any(
                |pending| matches!(pending, Pending::RefreshDetail(old) if *old == item_id(id)),
            ) {
                self.pending.push(Pending::RefreshDetail(item_id(id)));
            }
        }
        Ok(())
    }
    fn mark(&mut self, id: PartId) {
        if !self
            .pending
            .iter()
            .any(|pending| matches!(pending, Pending::Changed(existing) if *existing == id))
        {
            self.pending.push(Pending::Changed(id));
            self.pending_bytes = self.pending_bytes.saturating_add(32);
        }
    }
    pub fn clear(&mut self, observed: bool) {
        if observed {
            let ids = self
                .parts
                .iter()
                .filter(|part| public_part(part))
                .map(|part| item_id(part.id))
                .collect::<Vec<_>>();
            if !ids.is_empty() {
                self.pending.push(Pending::Removed(ids));
            }
        }
        self.reset();
    }
    pub fn views_for(&self, turn_id: TurnId, wanted: &HashSet<ItemId>) -> Vec<crate::ItemOverview> {
        let mut position = self.start_position;
        self.parts
            .iter()
            .filter_map(|part| {
                let current = position;
                position += item_count(part);
                wanted
                    .contains(&item_id(part.id))
                    .then(|| self.view_at(part, turn_id, current))
                    .flatten()
            })
            .collect()
    }
    pub fn timeline_facts(&self, turn_id: TurnId) -> Vec<crate::storage::timeline::Fact> {
        let mut position = self.start_position;
        self.parts
            .iter()
            .filter_map(|part| {
                let current = position;
                position += item_count(part);
                crate::storage::timeline::from_part(part, turn_id, current, self.is_active(part))
            })
            .collect()
    }
    pub fn timeline_changed(&mut self, turn_id: TurnId) -> bool {
        let facts = self.timeline_facts(turn_id);
        if facts == self.timeline {
            return false;
        }
        self.timeline = facts;
        true
    }
    pub fn take_changes(&mut self, turn_id: TurnId) -> Vec<ActiveChange> {
        self.pending_bytes = 0;
        let pending = std::mem::take(&mut self.pending);
        pending
            .into_iter()
            .filter_map(|change| match change {
                Pending::Changed(id) => self
                    .parts
                    .iter()
                    .find(|part| part.id == id)
                    .and_then(|part| self.view(part, turn_id))
                    .map(|item| ActiveChange::Upsert(Box::new(item))),
                Pending::Removed(ids) => Some(ActiveChange::Remove(ids)),
                Pending::RefreshDetail(item_id) => Some(ActiveChange::RefreshDetail { item_id }),
                Pending::Detail { item_id, operation } => {
                    Some(ActiveChange::Detail { item_id, operation })
                }
            })
            .collect()
    }
    pub fn discard_confirmed(&mut self) {
        self.output.clear();
        self.timeline.clear();
        self.reset();
    }
    fn reset(&mut self) {
        self.output.clear();
        self.parts.clear();
        self.states.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_and_summary_phases_agree_across_live_confirmed_and_step_views() {
        use crate::{ItemDurability, ItemOverview, ItemPhase, ItemPreview, StepPreviewBody};
        use ash_core::{Item, ItemBody, ItemSummary, ToolCallId, TurnCursor};

        let tool = |progress| ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: "test".into(),
            preview: Default::default(),
            progress,
        };
        let summary = |progress| ItemBody::Summary { progress };
        let values = vec![
            (
                tool(ToolProgress::Preparing {
                    input_text: String::new(),
                }),
                ItemPhase::Preparing,
            ),
            (
                tool(ToolProgress::Running {
                    input: serde_json::json!({}),
                }),
                ItemPhase::Running,
            ),
            (
                tool(ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Ok("ok".into()),
                }),
                ItemPhase::Finished,
            ),
            (
                tool(ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Err("failed".into()),
                }),
                ItemPhase::Failed,
            ),
            (
                summary(ItemSummary::Running {
                    started_at: "now".into(),
                }),
                ItemPhase::Running,
            ),
            (
                summary(ItemSummary::Finished {
                    text: "summary".into(),
                    covered: TurnCursor::EndOfTurn {
                        turn_id: TurnId::new(),
                    },
                    elapsed_seconds: 1,
                }),
                ItemPhase::Finished,
            ),
            (
                summary(ItemSummary::Failed {
                    elapsed_seconds: 1,
                    error: "failed".into(),
                }),
                ItemPhase::Failed,
            ),
            (
                summary(ItemSummary::Cancelled { elapsed_seconds: 1 }),
                ItemPhase::Cancelled,
            ),
        ];
        for (body, expected) in values {
            let part = Part::new(body.clone());
            let turn = TurnId::new();
            let item = Item {
                id: item_id(part.id),
                session_id: ash_core::SessionId::new(),
                turn_id: turn,
                position: 0,
                provider: None,
                body,
            };
            let mut active = ActiveParts::default();
            active.put(part.clone(), true).unwrap();
            let live = active.view(&part, turn).unwrap();
            let mut budget = usize::MAX;
            let confirmed =
                ItemOverview::new(&item, ItemDurability::Confirmed, &mut budget).unwrap();
            for view in [&live, &confirmed] {
                let phase = match &view.body {
                    ItemPreview::Tool { phase, .. } | ItemPreview::Summary { phase, .. } => *phase,
                    _ => panic!("expected tool or summary"),
                };
                assert_eq!(phase, expected);
            }
            let step = crate::StepPreview::from_part(&part).unwrap();
            let confirmed_step = crate::StepPreview::from_item(&item).unwrap();
            assert_eq!(step, confirmed_step);
            assert!(matches!(
                step.body,
                StepPreviewBody::Tool { .. } | StepPreviewBody::Summary { .. }
            ));
        }
    }
    #[test]
    fn output_fact_tracks_visibility_and_temporary_revocation() {
        let mut active = ActiveParts::default();
        let part = Part::text("   ");
        active.put(part.clone(), true).unwrap();
        assert!(!active.has_output());
        active
            .apply(
                PartChange::Append {
                    part_id: part.id,
                    text: "x".into(),
                },
                true,
            )
            .unwrap();
        assert!(active.has_output());
        active.clear(true);
        assert!(!active.has_output());
        let image = Part::new(Part::assistant_message(ash_core::MessageContent::Image {
            media_type: "image/png".into(),
            data: vec![1].into(),
            alt: None,
        }));
        active.put(image, true).unwrap();
        assert!(active.has_output());
        active.stage(&[], true).unwrap();
        assert!(!active.has_output());
    }
    #[test]
    fn timeline_detects_content_beyond_bounded_preview_without_token_churn() {
        let mut active = ActiveParts {
            start_position: 1,
            ..Default::default()
        };
        let part = Part::text(" ".repeat(crate::MESSAGE_TEXT_BYTES + 1));
        active.put(part.clone(), true).unwrap();
        let turn = TurnId::new();
        assert!(!active.timeline_changed(turn));
        active
            .apply(
                PartChange::Append {
                    part_id: part.id,
                    text: "x".into(),
                },
                true,
            )
            .unwrap();
        assert!(active.timeline_changed(turn));
        active
            .apply(
                PartChange::Append {
                    part_id: part.id,
                    text: "y".into(),
                },
                true,
            )
            .unwrap();
        assert!(!active.timeline_changed(turn));
        assert_eq!(active.timeline_facts(turn).len(), 1);
    }
    #[test]
    fn tool_preview_is_bounded_and_arguments_never_enter_public_changes() {
        let mut active = ActiveParts::default();
        let part = Part::new(ash_core::ItemBody::Tool {
            preview: ash_core::ToolPreview {
                description: "中".repeat(200),
                ..Default::default()
            }
            .into(),
            name: "custom".into(),
            call_id: ash_core::ToolCallId::new(),
            progress: ToolProgress::Running {
                input: serde_json::json!({"secret":"private"}),
            },
        });
        active.put(part, true).unwrap();
        let changes = active.take_changes(TurnId::new());
        let ActiveChange::Upsert(item) = &changes[0] else {
            panic!("expected item")
        };
        let json = serde_json::to_string(item).unwrap();
        assert!(!json.contains("private"));
        assert!(
            matches!(&item.body, crate::ItemPreview::Tool { description, .. } if description == &"中".repeat(160))
        );
    }
    #[test]
    fn fragments_coalesce_without_changing_item_identity() {
        let mut active = ActiveParts::default();
        let part = Part::text("中🙂");
        let id = part.id;
        let turn = TurnId::new();
        active.put(part, true).unwrap();
        active.take_changes(turn);
        for text in ["👋", "末尾"] {
            active
                .apply(
                    PartChange::Append {
                        part_id: id,
                        text: text.into(),
                    },
                    true,
                )
                .unwrap();
        }
        let changes = active.take_changes(turn);
        assert_eq!(changes.len(), 2);
        assert!(
            matches!(&changes[1], ActiveChange::Detail { operation: crate::ItemDetailOperation::TextAppend { utf16_offset: 3, text, .. }, .. } if text == "👋末尾")
        );
        assert!(matches!(&changes[0],ActiveChange::Upsert(item) if item.id==item_id(id)));
        assert!(
            matches!(active.parts[0].body.output(), Some(ItemBody::Message { content, .. }) if matches!(content.as_slice(), [MessageContent::Text { text }] if text == "中🙂👋末尾"))
        );
    }
    #[test]
    fn replacement_and_append_in_same_batch_do_not_replay_text_twice() {
        let mut active = ActiveParts::default();
        let part = Part::text("base");
        let id = part.id;
        active.put(part, true).unwrap();
        active
            .apply(
                PartChange::Append {
                    part_id: id,
                    text: " delta".into(),
                },
                true,
            )
            .unwrap();
        let changes = active.take_changes(TurnId::new());
        assert!(changes.iter().any(|change| matches!(change, ActiveChange::RefreshDetail { item_id: changed } if *changed == item_id(id))));
        assert!(!changes
            .iter()
            .any(|change| matches!(change, ActiveChange::Detail { .. })));
    }
    #[test]
    fn ending_reasoning_rejects_appends_and_clear_revokes_identity() {
        let mut active = ActiveParts::default();
        let part = Part::new(ash_core::ItemBody::Reasoning {
            text: "thinking".into(),
            elapsed_seconds: 0,
        });
        let id = part.id;
        let turn = TurnId::new();
        active.put(part, true).unwrap();
        active.take_changes(turn);
        active
            .apply(
                PartChange::FinishReasoning {
                    part_id: id,
                    elapsed_seconds: 2,
                },
                true,
            )
            .unwrap();
        assert!(active
            .apply(
                PartChange::Append {
                    part_id: id,
                    text: "late".into()
                },
                true
            )
            .is_err());
        active.clear(true);
        assert!(active
            .take_changes(turn)
            .iter()
            .any(|change| matches!(change,ActiveChange::Remove(ids) if ids==&[item_id(id)])));
    }
    #[test]
    fn staged_tool_detail_keeps_public_metadata_but_never_image_bytes_or_provider() {
        let mut active = ActiveParts::default();
        let part = Part::new(ash_core::ItemBody::Tool {
            preview: ash_core::ToolPreview::text("not in detail").into(),
            name: "tool".into(),
            call_id: ash_core::ToolCallId::new(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"arg":"value"}),
                result: Ok(ash_core::ToolOutput::with_attachments(
                    "ok",
                    vec![ash_core::Content::Image {
                        media_type: "image/png".into(),
                        data: vec![255; 32].into(),
                    }],
                )),
            },
        });
        active.put(part.clone(), true).unwrap();
        let detail = active.detail(&part, TurnId::new()).unwrap().unwrap();
        let json = serde_json::to_string(&detail).unwrap();
        assert!(json.contains("image/png"));
        assert!(!json.contains("255,255"));
        assert!(!json.contains("not in detail"));
        assert!(active.take_changes(detail.turn_id).iter().any(|change| matches!(change, ActiveChange::RefreshDetail { item_id } if *item_id == detail.id)));
    }
    #[test]
    fn receipt_batch_advances_position_by_number_of_canonical_inputs() {
        let mut active = ActiveParts {
            start_position: 9,
            ..Default::default()
        };
        let receipt = Part {
            id: ash_core::PartId::new(),
            body: PartBody::Received {
                input_ids: vec![
                    ash_core::ItemId::new(),
                    ash_core::ItemId::new(),
                    ash_core::ItemId::new(),
                ],
            },
            provider: None,
        };
        let text = Part::text("answer");
        active.put(receipt.clone(), true).unwrap();
        assert!(active.take_changes(TurnId::new()).is_empty());
        let mut changed = receipt.clone();
        if let PartBody::Received { input_ids } = &mut changed.body {
            input_ids.pop();
        }
        assert!(active.put(changed, true).is_err());
        active.put(text.clone(), false).unwrap();
        assert_eq!(active.view(&text, TurnId::new()).unwrap().position, 12);
    }
    #[test]
    fn staging_does_not_reorder_existing_parallel_tools_or_mutate_on_failure() {
        let mut active = ActiveParts::default();
        let first = Part::text("first");
        let second = Part::text("second");
        active.put(first.clone(), false).unwrap();
        active.put(second.clone(), false).unwrap();
        assert!(active
            .stage(&[second.clone(), first.clone()], true)
            .is_err());
        assert_eq!(active.parts, [first, second]);
        assert!(active.take_changes(TurnId::new()).is_empty());
    }
}
