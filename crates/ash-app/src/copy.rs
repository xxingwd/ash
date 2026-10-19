//! Pure history selection and identity mapping shared by Copy and Fork.
use crate::{storage::Result, ForkPoint};
use ash_core::{
    AppError, Entry, EntryBody, EntryId, InputProcessing, InputSource, Item, SessionId, Turn,
    TurnId, TurnResult, TurnStats,
};
use std::collections::{HashMap, HashSet};

pub(crate) fn history(
    source: SessionId,
    destination: SessionId,
    turns: Vec<Turn>,
    mut entries: Vec<Entry>,
    point: Option<ForkPoint>,
) -> Result<(Vec<Turn>, Vec<Entry>)> {
    let original_counts = turn_counts(&entries);
    entries = select_prefix(entries, point)?;
    let selected_counts = turn_counts(&entries);
    let entry_ids: HashMap<_, _> = entries.iter().map(|e| (e.id, EntryId::new())).collect();
    let selected_turns: HashSet<_> = entries.iter().filter_map(Entry::turn_id).collect();
    let turn_ids: HashMap<_, _> = turns
        .iter()
        .filter(|t| point.is_none() || selected_turns.contains(&t.id))
        .map(|t| (t.id, TurnId::new()))
        .collect();
    let mut copied_turns = Vec::new();
    for mut t in turns {
        let Some(&new_id) = turn_ids.get(&t.id) else {
            continue;
        };
        // A cut inside a Turn cannot claim its final result or whole-Turn usage.
        if point.is_some() && selected_counts.get(&t.id) != original_counts.get(&t.id) {
            t.result = Some(TurnResult::Truncated);
            t.confirmed_usage = TurnStats::default();
        }
        t.id = new_id;
        t.session_id = destination;
        copied_turns.push(t);
    }
    for entry in &mut entries {
        remap_entry(entry, source, destination, &entry_ids, &turn_ids)?;
    }
    Ok((copied_turns, entries))
}

fn turn_counts(entries: &[Entry]) -> HashMap<TurnId, usize> {
    entries
        .iter()
        .filter_map(Entry::turn_id)
        .fold(HashMap::new(), |mut counts, id| {
            *counts.entry(id).or_default() += 1;
            counts
        })
}
fn select_prefix(mut entries: Vec<Entry>, point: Option<ForkPoint>) -> Result<Vec<Entry>> {
    if let Some(point) = point {
        let (id, through) = match point {
            ForkPoint::Before { entry_id } => (entry_id, false),
            ForkPoint::Through { entry_id } => (entry_id, true),
        };
        let boundary = entries
            .iter()
            .find(|e| e.id == id && e.discarded_at.is_none())
            .and_then(Entry::history_seq)
            .ok_or(AppError::Conflict)?
            .0;
        let end = if through { boundary } else { boundary - 1 };
        let outputs: HashSet<_> = entries
            .iter()
            .filter(|e| e.history_seq().is_some_and(|s| s.0 <= end) && e.discarded_at.is_none())
            .map(|e| e.id)
            .collect();
        entries.retain(|e| e.discarded_at.is_none() && (e.history_seq().is_some_and(|s|s.0<=end) || matches!(e.body,EntryBody::Input { processing:InputProcessing::ConsumedBy {entry_id,..}, .. } if outputs.contains(&entry_id))));
    }
    Ok(entries)
}
fn remap_entry(
    e: &mut Entry,
    source: SessionId,
    destination: SessionId,
    entry_ids: &HashMap<EntryId, EntryId>,
    turn_ids: &HashMap<TurnId, TurnId>,
) -> Result<()> {
    e.id = entry_ids.get(&e.id).copied().ok_or(AppError::Conflict)?;
    e.session_id = destination;
    match &mut e.body {
        EntryBody::Input {
            source: origin,
            in_reply_to,
            processing,
            ..
        } => {
            if let InputSource::Agent {
                turn_id, entry_id, ..
            } = origin
            {
                *turn_id = turn_ids.get(turn_id).copied().unwrap_or(*turn_id);
                *entry_id = entry_ids.get(entry_id).copied().unwrap_or(*entry_id);
            }
            *in_reply_to = in_reply_to.map(|id| entry_ids.get(&id).copied().unwrap_or(id));
            match processing {
                InputProcessing::Turn { turn_id, .. } => {
                    *turn_id = turn_ids.get(turn_id).copied().ok_or(AppError::Conflict)?
                }
                InputProcessing::ConsumedBy { entry_id, .. } => {
                    *entry_id = entry_ids.get(entry_id).copied().ok_or(AppError::Conflict)?
                }
                InputProcessing::Pending => {}
            }
        }
        EntryBody::Output { turn_id, items, .. } => {
            *turn_id = turn_ids.get(turn_id).copied().ok_or(AppError::Conflict)?;
            // Opaque provider continuation can depend on the original conversation.
            items.retain(|item| !matches!(item, Item::Continuation(_)));
            for item in items {
                if let Item::ToolCall(call) = item {
                    if let Ok(result) = &mut call.result {
                        for received in &mut result.messages {
                            if let Some(&id) = entry_ids.get(&received.entry_id) {
                                received.entry_id = id;
                            }
                            if received.session_id == source {
                                received.session_id = destination;
                            }
                        }
                    }
                }
            }
        }
        EntryBody::Summary { turn_id, .. } => {
            *turn_id = turn_ids.get(turn_id).copied().ok_or(AppError::Conflict)?
        }
    }
    Ok(())
}
