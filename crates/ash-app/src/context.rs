use crate::storage::Store;
use ash_agent::engine::{Compaction, Context};
use ash_core::{
    AshError, Content, Entry, EntryBody, Input, InputSource, ModelContext, Step, TurnId,
};
use std::sync::Arc;

/// Context is a pure projection of committed entries; pending inputs never enter it.
pub(crate) async fn load(
    store: &Store,
    session_id: ash_core::SessionId,
    current: Option<TurnId>,
) -> Result<Context, AshError> {
    let entries = store.context_entries(session_id).await?;
    let mut model = projection(&entries, current);
    let input_positions = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| matches!(e.body, EntryBody::Input { .. }).then_some(i))
        .collect::<Vec<_>>();
    let keep = if current.is_some() {
        input_positions.len().saturating_sub(2)
    } else {
        input_positions.len().saturating_sub(1)
    };
    let split = if input_positions.len() <= 1 && current.is_none() {
        entries.len()
    } else {
        input_positions.get(keep).copied().unwrap_or(0)
    };
    let covered = entries[..split]
        .iter()
        .filter(|e| !matches!(e.body, EntryBody::Summary { .. }))
        .filter_map(|e| e.history_seq())
        .max();
    let compaction = if let Some(covered_through) = covered {
        let prefix = projection(&entries[..split], None);
        let retained = projection(&entries[split..], current);
        Some(Compaction {
            covered_through,
            prefix,
            retained,
        })
    } else {
        None
    };
    // An empty current overlay is meaningful only for ordinary input Turns.
    if current.is_none() {
        model = model.without_current();
    }
    Ok(Context { model, compaction })
}
fn projection(entries: &[Arc<Entry>], current: Option<TurnId>) -> ModelContext {
    let has_summary = entries
        .iter()
        .any(|entry| matches!(entry.body, EntryBody::Summary { .. }));
    let mut result = ModelContext::default();
    let mut input: Option<Input> = None;
    let mut steps = Vec::new();
    let mut turn = None;
    for entry in entries {
        match &entry.body {
            EntryBody::Summary { text, .. } => {
                result = result.with_summary(text.clone());
            }
            EntryBody::Input {
                input: next,
                source,
                processing,
                ..
            } => {
                if let Some(previous) = input.take() {
                    result.push(previous, std::mem::take(&mut steps));
                }
                let mut next = next.clone();
                if let InputSource::Agent {
                    turn_id,
                    entry_id,
                    tool_call_id,
                } = source
                {
                    let origin = format!("<agent_message source_turn=\"{turn_id}\" source_entry=\"{entry_id}\" call=\"{tool_call_id}\">");
                    next.content.insert(0, Content::Text(origin));
                    next.content.push(Content::Text("</agent_message>".into()));
                }
                input = Some(next);
                turn = match processing {
                    ash_core::InputProcessing::Turn { turn_id, .. } => Some(*turn_id),
                    _ => None,
                };
            }
            EntryBody::Output { items, .. } => {
                let filtered = items
                    .iter()
                    .filter(|item| !has_summary || !matches!(item, ash_core::Item::Continuation(_)))
                    .cloned()
                    .collect();
                steps.push(Arc::new(Step { items: filtered }));
            }
        }
    }
    if let Some(input) = input {
        if turn == current && current.is_some() {
            result = result.with_current(input, steps);
        } else {
            result.push(input, steps);
        }
    }
    result
}
