use crate::{PartDurability, PartOperation, PartView, Utf16Units};
use ash_agent::engine::PartChange;
use ash_core::ByteCount as Count;
use ash_core::{AppError, AshError, Part, PartBody, PartId, ToolProgress};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(crate) struct ActiveParts {
    pub parts: Vec<Part>,
    pub start_position: u64,
    states: HashMap<PartId, PartState>,
    pending: Vec<PartOperation>,
    pub bytes: usize,
    pub pending_bytes: usize,
}
#[derive(Default)]
struct PartState {
    offset: Option<u64>,
    ended: bool,
    bytes: usize,
}
impl ActiveParts {
    pub fn is_active(&self, part: &Part) -> bool {
        match &part.body {
            PartBody::Reasoning { .. } => {
                !self.states.get(&part.id).is_some_and(|state| state.ended)
            }
            PartBody::Tool { progress, .. } => !matches!(progress, ToolProgress::Finished { .. }),
            PartBody::Summary { progress } => {
                matches!(progress, ash_core::SummaryProgress::Running { .. })
            }
            _ => false,
        }
    }
    pub fn view(&self, part: &Part) -> Option<PartView> {
        let position = self
            .parts
            .iter()
            .position(|candidate| candidate.id == part.id)?;
        let mut view = PartView::new(
            part,
            PartDurability::Temporary,
            self.start_position + position as u64,
        )?;
        if let crate::PartContent::Reasoning { finished, .. } = &mut view.body {
            *finished = self.states.get(&part.id).is_some_and(|state| state.ended);
        }
        Some(view)
    }
    pub fn stage(&mut self, parts: &[Part], observed: bool) -> Result<(), AshError> {
        let ids: HashSet<_> = parts.iter().map(|part| part.id).collect();
        if ids.len() != parts.len() || parts.iter().any(|part| !part.is_confirmable()) {
            return Err(AppError::Conflict.into());
        }
        let assembled = self
            .parts
            .iter()
            .filter(|part| ids.contains(&part.id))
            .map(|part| part.id)
            .chain(
                parts
                    .iter()
                    .filter(|part| !self.parts.iter().any(|old| old.id == part.id))
                    .map(|part| part.id),
            );
        if assembled.ne(parts.iter().map(|part| part.id)) {
            return Err(AppError::Conflict.into());
        }
        for part in parts {
            self.validate(part)?;
        }
        let removed = self
            .parts
            .iter()
            .filter(|part| !ids.contains(&part.id))
            .filter(|part| !matches!(part.body, PartBody::ContextBaseline { .. }))
            .map(|part| part.id)
            .collect::<Vec<_>>();
        if observed && !removed.is_empty() {
            self.push(PartOperation::Remove { part_ids: removed });
        }
        self.parts.retain(|part| ids.contains(&part.id));
        self.states.retain(|id, _| ids.contains(id));
        self.bytes = self.states.values().map(|state| state.bytes).sum();
        for part in parts {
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
            PartChange::Append { part_id, text } => self.append(part_id, text, observed),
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
                let PartBody::Reasoning {
                    elapsed_seconds: elapsed,
                    ..
                } = &mut part.body
                else {
                    return Err(AppError::Conflict.into());
                };
                *elapsed = elapsed_seconds;
                state.ended = true;
                if observed {
                    self.push(PartOperation::FinishReasoning {
                        part_id,
                        elapsed_seconds,
                    });
                }
                Ok(())
            }
        }
    }
    pub fn put(&mut self, part: Part, observed: bool) -> Result<(), AshError> {
        self.validate(&part)?;
        let index = self.parts.iter().position(|old| old.id == part.id);
        let position = self.start_position + index.unwrap_or(self.parts.len()) as u64;
        let public = PartView::new(&part, PartDurability::Temporary, position);
        let size = public
            .as_ref()
            .map(|public| {
                let mut count = Count(0);
                serde_json::to_writer(&mut count, public)
                    .map_err(|error| AshError::Storage(error.to_string()))?;
                Ok::<_, AshError>(count.0)
            })
            .transpose()?;
        let operation = if observed {
            match index.map(|index| &self.parts[index].body) {
                Some(old) if *old == part.body => None,
                Some(PartBody::Tool {
                    progress: ToolProgress::Preparing { .. },
                    ..
                }) => match &part.body {
                    PartBody::Tool {
                        preview,
                        progress: ToolProgress::Running { .. },
                        ..
                    } => Some(PartOperation::StartTool {
                        part_id: part.id,
                        preview: preview.as_ref().clone(),
                    }),
                    _ => public.map(|part| PartOperation::Replace { part }),
                },
                Some(PartBody::Tool {
                    progress: ToolProgress::Running { .. },
                    ..
                }) => match &part.body {
                    PartBody::Tool {
                        preview,
                        progress: ToolProgress::Finished { result, .. },
                        ..
                    } => Some(PartOperation::FinishTool {
                        preview: preview.as_ref().clone(),
                        part_id: part.id,
                        result: result.into(),
                    }),
                    _ => return Err(AppError::Conflict.into()),
                },
                Some(_) => public.map(|part| PartOperation::Replace { part }),
                None => public.map(|part| PartOperation::Insert { part }),
            }
        } else {
            None
        };
        let state = self.states.entry(part.id).or_default();
        if let Some(size) = size {
            self.bytes = self.bytes.saturating_sub(state.bytes).saturating_add(size);
            state.bytes = size;
        }
        state.offset = match &part.body {
            PartBody::Text { text } | PartBody::Reasoning { text, .. } => {
                Some(text.encode_utf16().count() as u64)
            }
            _ => None,
        };
        state.ended |= matches!(
            part.body,
            PartBody::Tool {
                progress: ToolProgress::Finished { .. },
                ..
            }
        );
        match index {
            Some(index) => self.parts[index] = part,
            None => self.parts.push(part),
        }
        if let Some(operation) = operation {
            self.push(operation);
        }
        Ok(())
    }
    fn validate(&self, part: &Part) -> Result<(), AshError> {
        if let Some(old) = self.parts.iter().find(|old| old.id == part.id) {
            if std::mem::discriminant(&old.body) != std::mem::discriminant(&part.body) {
                return Err(AppError::Conflict.into());
            }
            if self.states.get(&part.id).is_some_and(|state| state.ended) && old.body != part.body {
                return Err(AppError::Conflict.into());
            }
            if let PartBody::Tool {
                call_id,
                name,
                progress,
                ..
            } = &old.body
            {
                let PartBody::Tool {
                    call_id: next_id,
                    name: next_name,
                    progress: next,
                    ..
                } = &part.body
                else {
                    return Err(AppError::Conflict.into());
                };
                if call_id != next_id
                    || name != next_name
                    || (matches!(progress, ToolProgress::Running { .. })
                        && !matches!(next, ToolProgress::Finished { .. })
                        && progress != next)
                {
                    return Err(AppError::Conflict.into());
                }
            }
        }
        Ok(())
    }
    fn append(&mut self, part_id: PartId, text: String, observed: bool) -> Result<(), AshError> {
        let state = self.states.get_mut(&part_id).ok_or(AppError::Conflict)?;
        if state.ended {
            return Err(AppError::Conflict.into());
        }
        let offset = state.offset.as_mut().ok_or(AppError::Conflict)?;
        let baseline = Utf16Units(*offset);

        let part = self
            .parts
            .iter_mut()
            .find(|part| part.id == part_id)
            .ok_or(AppError::Conflict)?;
        match &mut part.body {
            PartBody::Text { text: current } | PartBody::Reasoning { text: current, .. } => {
                current.push_str(&text)
            }
            _ => return Err(AppError::Conflict.into()),
        }
        *offset = offset.saturating_add(text.encode_utf16().count() as u64);
        {
            let mut count = Count(0);
            serde_json::to_writer(&mut count, &text)
                .map_err(|error| AshError::Storage(error.to_string()))?;
            let growth = count.0.saturating_sub(2);
            state.bytes += growth;
            self.bytes += growth;
        }
        if observed {
            self.push(PartOperation::Append {
                part_id,
                offset: baseline,
                text,
            });
        }
        Ok(())
    }
    fn push(&mut self, operation: PartOperation) {
        let mut count = Count(0);
        if serde_json::to_writer(&mut count, &operation).is_ok() {
            self.pending_bytes = self.pending_bytes.saturating_add(count.0);
        }
        if let (
            Some(PartOperation::Append {
                part_id: old,
                text: buffer,
                ..
            }),
            PartOperation::Append { part_id, text, .. },
        ) = (self.pending.last_mut(), &operation)
        {
            if old == part_id {
                buffer.push_str(text);
                return;
            }
        }
        self.pending.push(operation);
    }
    pub fn clear(&mut self, observed: bool) {
        if observed {
            let part_ids = self
                .parts
                .iter()
                .filter(|part| !matches!(part.body, PartBody::ContextBaseline { .. }))
                .map(|part| part.id)
                .collect::<Vec<_>>();
            if !part_ids.is_empty() {
                self.push(PartOperation::Remove { part_ids });
            }
        }
        self.reset();
    }
    pub fn drain(&mut self) -> Vec<PartOperation> {
        self.pending_bytes = 0;
        std::mem::take(&mut self.pending)
    }
    pub fn discard_confirmed(&mut self) {
        self.start_position += self.parts.len() as u64;
        self.reset();
    }
    pub fn metadata(&self) -> impl Iterator<Item = crate::PartMetadata> + '_ {
        self.parts
            .iter()
            .enumerate()
            .filter_map(|(position, part)| {
                self.states
                    .get(&part.id)
                    .filter(|state| state.bytes > 0)
                    .map(|state| crate::PartMetadata {
                        id: part.id,
                        position: self.start_position + position as u64,
                        bytes: state.bytes,
                    })
            })
    }
    fn reset(&mut self) {
        self.parts.clear();
        self.states.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_arguments_and_outputs_never_enter_public_operations_or_size() {
        let mut active = ActiveParts::default();
        let mut part = Part::new(PartBody::Tool {
            preview: Default::default(),
            name: "mcp_custom".into(),
            call_id: ash_core::ToolCallId::new(),
            progress: ToolProgress::Preparing {
                input_text: "private".repeat(100_000),
            },
        });
        let id = part.id;
        active.put(part.clone(), true).unwrap();
        active.drain();
        assert!(active.bytes < 1024);
        assert!(active.append(id, "private".into(), true).is_err());
        part.body = PartBody::Tool {
            preview: ash_core::ToolPreview::text("small summary").into(),
            name: "mcp_custom".into(),
            call_id: match &part.body {
                PartBody::Tool { call_id, .. } => call_id.clone(),
                _ => unreachable!(),
            },
            progress: ToolProgress::Running {
                input: serde_json::json!({"secret":"private".repeat(100_000)}),
            },
        };
        active.put(part.clone(), true).unwrap();
        assert!(active.bytes < 1024);
        let operations = serde_json::to_string(&active.drain()).unwrap();
        assert!(!operations.contains("private"));
        assert!(operations.contains("small summary"));
        if let PartBody::Tool { progress, .. } = &mut part.body {
            *progress = ToolProgress::Finished {
                input: serde_json::json!({"secret":"private"}),
                result: Ok(ash_core::ToolOutput::from("hidden output")),
            };
        }
        active.put(part, true).unwrap();
        let operations = serde_json::to_string(&active.drain()).unwrap();
        assert!(!operations.contains("private"));
        assert!(!operations.contains("hidden output"));
    }
    #[test]
    fn coalesces_fragments_at_utf16_offsets_without_changing_identity() {
        let mut active = ActiveParts::default();
        let part = Part::new(PartBody::Text {
            text: "中🙂".into(),
        });
        let id = part.id;
        active.put(part, true).unwrap();
        active.drain();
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
        let changes = active.drain();
        assert!(
            matches!(&changes[..],[PartOperation::Append { part_id,offset:Utf16Units(3),text }] if *part_id==id && text=="👋末尾")
        );
        assert!(matches!(&active.parts[0].body,PartBody::Text { text } if text=="中🙂👋末尾"));
    }
    #[test]
    fn ending_reasoning_rejects_appends_and_clear_revokes_only_public_parts() {
        let mut active = ActiveParts::default();
        let part = Part::new(PartBody::Reasoning {
            text: "thinking".into(),
            elapsed_seconds: 0,
        });
        let id = part.id;
        active.put(part, true).unwrap();
        active.drain();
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
        assert!(
            matches!(&active.drain()[..],[PartOperation::FinishReasoning { .. },PartOperation::Remove { part_ids }] if part_ids==&[id])
        );
        assert_eq!(active.bytes, 0);
    }
    #[test]
    fn staging_does_not_reorder_existing_parallel_tools_or_mutate_on_failure() {
        let mut active = ActiveParts::default();
        let first = Part::new(PartBody::Text {
            text: "first".into(),
        });
        let second = Part::new(PartBody::Text {
            text: "second".into(),
        });
        active.put(first.clone(), false).unwrap();
        active.put(second.clone(), false).unwrap();
        assert!(active
            .stage(&[second.clone(), first.clone()], true)
            .is_err());
        assert_eq!(active.parts, [first, second]);
        assert!(active.drain().is_empty());
    }
}
