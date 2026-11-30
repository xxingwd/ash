//! Offline schema27 inspection and explicit backup-first Turn/Item migration.
use crate::InspectionError;
use ash_core::{ItemId, Reference, SessionId, TurnCursor, TurnId, TurnState};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::path::Path;

#[cfg(test)]
#[path = "bot_migration_integration_tests.rs"]
mod bots_integration_tests;
#[cfg(test)]
#[path = "branch_operation_integration_tests.rs"]
mod branch_operation_tests;
#[cfg(test)]
#[path = "creation_integration_tests.rs"]
mod creation_integration_tests;
#[cfg(test)]
#[path = "migration_fixture.rs"]
mod fixture;
#[cfg(test)]
#[path = "foundation_integration_tests.rs"]
mod foundation_tests;
#[cfg(test)]
#[path = "goal_migration_integration_tests.rs"]
mod goal_integration_tests;
#[cfg(test)]
#[path = "migration_tests.rs"]
mod tests;

#[derive(Debug, Serialize)]
pub struct Inspection {
    pub scope: &'static str,
    pub apply_supported: bool,
    pub source_messages: usize,
    pub source_sessions: usize,
    pub source_branches: usize,
    pub target_turns: usize,
    pub target_items: usize,
    pub target_images: usize,
    pub converted_goal_records: usize,
    pub converted_host_operations: usize,
    pub target_branches: usize,
    pub target_projects: usize,
    pub target_sessions: usize,
    pub target_preferences: usize,
    pub target_workspaces: usize,
    pub converted_agent_creations: usize,
    pub converted_bot_rows: usize,
    pub target_storage_verified: bool,
    pub message_references: usize,
    pub part_references: usize,
    pub preserved_prefixes: usize,
    pub running_turns: usize,
    pub unproven_initial_consumption: usize,
    pub raw_promotions: usize,
    pub branch_metadata: usize,
    pub unconverted_domains: Vec<DomainCount>,
}

#[derive(Debug, Serialize)]
pub struct DomainCount {
    pub domain: &'static str,
    pub records: u64,
}

/// Inspect one stopped schema27 data directory without creating it or recovering work.
///
/// The result is a conversion preflight, not permission to upgrade the database.
/// No content, private tools, provider data or configuration is returned. The
/// current implementation is deliberately conservative about supported schema shape.
/// SQLite may need its existing WAL sidecars; this does not open in immutable mode.
#[cfg(test)]
pub fn inspect(directory: &Path) -> Result<Inspection, InspectionError> {
    crate::storage::inspect_snapshot(directory, |snapshot| {
        let mut target =
            rusqlite::Connection::open_in_memory().map_err(|_| InspectionError::TargetStorage)?;
        convert(snapshot, &mut target)
    })
}

/// Apply an offline migration after creating and verifying a new SQLite backup.
///
/// The data directory must be stopped, including any external SQLite clients.
/// No interrupted work is recovered or resumed by this operation.
#[cfg(test)]
pub fn apply(directory: &Path, backup: &Path) -> Result<Inspection, InspectionError> {
    crate::database::apply(directory, backup, |source, target| {
        let mut report = convert(crate::storage::inspection::snapshot(source)?, target)?;
        report.scope = "turn_item_migration";
        report.apply_supported = true;
        Ok((report, true))
    })
}

pub(crate) fn convert(
    snapshot: crate::storage::inspection::Snapshot,
    target: &mut rusqlite::Connection,
) -> Result<Inspection, InspectionError> {
    let source_messages = snapshot.messages.len();
    let source_branches = snapshot.branches.len();
    let sessions = &snapshot.foundation.sessions;
    let source_sessions = sessions.len();
    let preserved_prefixes = snapshot
        .messages
        .iter()
        .filter(|message| message.result() == Some(&crate::legacy::MessageResult::Preserved))
        .count();
    let raw_promotions = snapshot
        .message_metadata
        .iter()
        .filter(|(_, _, promotion)| promotion.is_some())
        .count();
    validate_source_metadata(&snapshot.messages, &snapshot.message_metadata)?;
    let converted = crate::turn_migration::convert(&snapshot.messages, &snapshot.branches)
        .map_err(|_| InspectionError::Conversion)?;
    validate(&converted)?;
    let goals =
        crate::goal_migration::convert(snapshot.goals, sessions, &snapshot.messages, &converted)
            .map_err(|_| InspectionError::Conversion)?;
    let branches = crate::branch_migration::convert(
        &snapshot.branches,
        &snapshot.branch_metadata,
        &snapshot.messages,
        &snapshot.message_metadata,
        &converted,
    )
    .map_err(|_| InspectionError::Conversion)?;
    let operations = crate::operation_migration::convert(
        snapshot.operations,
        sessions,
        &snapshot.messages,
        &converted,
    )
    .map_err(|_| InspectionError::Conversion)?;
    let creations = crate::creation_migration::convert(
        snapshot.creations,
        sessions,
        &snapshot.messages,
        &converted,
        &operations,
    )
    .map_err(|_| InspectionError::Conversion)?;
    let projects: Vec<_> = snapshot
        .foundation
        .projects
        .iter()
        .map(|row| row.project.clone())
        .collect();
    let bots = crate::bot_migration::convert(
        snapshot.bots,
        sessions,
        &projects,
        &snapshot.messages,
        &converted,
    )
    .map_err(|_| InspectionError::Conversion)?;
    let candidate = crate::turn_storage::Candidate {
        turns: &converted.turns,
        items: &converted.items,
        goals: &goals,
        branches: &branches,
        operations: &operations,
        foundation: &snapshot.foundation,
        creations: &creations,
        bots: &bots,
    };
    let stored = crate::turn_storage::import_verified(target, &candidate)
        .map_err(|_| InspectionError::TargetStorage)?;
    if snapshot.domains != stored.domains {
        return Err(InspectionError::TargetStorage);
    }
    for session in sessions {
        if !converted.branches.iter().any(|branch| {
            branch.id == session.selected_branch_id && branch.session_id == session.id
        }) {
            return Err(InspectionError::Facts);
        }
    }
    if snapshot.branch_metadata.len() != source_branches
        || snapshot.message_metadata.len() != source_messages
    {
        return Err(InspectionError::Facts);
    }
    let running_turns = converted
        .turns
        .iter()
        .filter(|turn| matches!(turn.state, TurnState::Running { .. }))
        .count();
    Ok(Inspection {
        scope: "turn_item_conversion_only",
        apply_supported: false,
        source_messages,
        source_sessions,
        source_branches,
        target_turns: stored.turns,
        target_items: stored.items,
        target_images: stored.images,
        converted_goal_records: stored.goals,
        converted_host_operations: stored.operations,
        target_branches: stored.branches,
        target_projects: stored.projects,
        target_sessions: stored.sessions,
        target_preferences: stored.preferences,
        target_workspaces: stored.workspaces,
        converted_agent_creations: stored.creations,
        converted_bot_rows: stored.bot_rows,
        target_storage_verified: true,
        message_references: converted.references.len(),
        part_references: converted.part_references.len(),
        preserved_prefixes,
        running_turns,
        unproven_initial_consumption: converted.unproven_initial_consumption,
        raw_promotions,
        branch_metadata: snapshot.branch_metadata.len(),
        unconverted_domains: vec![],
    })
}

fn validate_source_metadata(
    messages: &[crate::legacy::Message],
    metadata: &[(
        ash_core::MessageId,
        Option<i64>,
        Option<ash_core::MessageId>,
    )],
) -> Result<(), InspectionError> {
    let messages: HashMap<_, _> = messages
        .iter()
        .map(|message| (message.id, message))
        .collect();
    let depths: HashMap<_, _> = metadata
        .iter()
        .map(|(id, depth, _)| (*id, *depth))
        .collect();
    for (id, depth, promotion) in metadata {
        let message = messages.get(id).ok_or(InspectionError::Facts)?;
        match (depth, message.parent_id) {
            (None, None) | (Some(0), None) => {}
            (Some(depth), Some(parent)) if *depth > 0 => {
                if depths.get(&parent) != Some(&Some(depth - 1))
                    || !messages
                        .get(&parent)
                        .is_some_and(|parent| parent.session_id == message.session_id)
                {
                    return Err(InspectionError::Facts);
                }
            }
            _ => return Err(InspectionError::Facts),
        }
        if let Some(target) = promotion {
            let execution = messages.get(target).ok_or(InspectionError::Facts)?;
            let owner_matches = match message.delivery() {
                Some(crate::legacy::Delivery::Queued) => execution.is_running(),
                Some(crate::legacy::Delivery::Consumed { by }) => by.message_id == *target,
                _ => false,
            };
            if message.input_mode() != Some(ash_core::InputMode::Followup)
                || execution.session_id != message.session_id
                || execution.branch_id != message.branch_id
                || !owner_matches
            {
                return Err(InspectionError::Facts);
            }
        }
    }
    Ok(())
}

fn validate(converted: &crate::turn_migration::Converted) -> Result<(), InspectionError> {
    use crate::turn_migration::ConvertedHead;
    let turns: HashMap<TurnId, _> = converted.turns.iter().map(|turn| (turn.id, turn)).collect();
    let items: HashMap<ItemId, _> = converted.items.iter().map(|item| (item.id, item)).collect();
    if turns.len() != converted.turns.len() || items.len() != converted.items.len() {
        return Err(InspectionError::Facts);
    }
    let cursor = |session: SessionId, cursor: TurnCursor| -> bool {
        match cursor {
            TurnCursor::EndOfTurn { turn_id } => turns.get(&turn_id).is_some_and(|turn| {
                turn.session_id == session && matches!(turn.state, TurnState::Finished { .. })
            }),
            TurnCursor::ThroughItem { turn_id, item_id } => {
                turns.get(&turn_id).is_some_and(|turn| {
                    turn.session_id == session
                        && matches!(
                            turn.state,
                            TurnState::Running { .. } | TurnState::Finished { .. }
                        )
                }) && items
                    .get(&item_id)
                    .is_some_and(|item| item.turn_id == turn_id && item.session_id == session)
            }
        }
    };
    let mut positions = HashMap::<TurnId, HashSet<u64>>::new();
    for item in &converted.items {
        if !positions
            .entry(item.turn_id)
            .or_default()
            .insert(item.position)
        {
            return Err(InspectionError::Facts);
        }
        if let ash_core::ItemBody::Summary {
            progress: ash_core::ItemSummary::Finished { covered, .. },
        } = &item.body
        {
            if !cursor(item.session_id, *covered) {
                return Err(InspectionError::Facts);
            }
            if let TurnCursor::ThroughItem { turn_id, item_id } = covered {
                if *turn_id == item.turn_id
                    && !items
                        .get(item_id)
                        .is_some_and(|covered| covered.position < item.position)
                {
                    return Err(InspectionError::Facts);
                }
            }
        }
        if !turns
            .get(&item.turn_id)
            .is_some_and(|turn| turn.session_id == item.session_id)
        {
            return Err(InspectionError::Facts);
        }
    }
    for order in positions.values() {
        if order
            .iter()
            .copied()
            .max()
            .is_some_and(|last| last != order.len() as u64 - 1)
        {
            return Err(InspectionError::Facts);
        }
    }
    for turn in &converted.turns {
        match &turn.state {
            TurnState::Pending { first_item } | TurnState::Withdrawn { first_item, .. } => {
                if !items
                    .get(first_item)
                    .is_some_and(|item| item.turn_id == turn.id && item.position == 0)
                {
                    return Err(InspectionError::Facts);
                }
            }
            TurnState::Running {
                parent,
                consumed_through,
                ..
            }
            | TurnState::Finished {
                parent,
                consumed_through,
                ..
            } => {
                if parent.is_some_and(|parent| !cursor(turn.session_id, parent))
                    || consumed_through.is_some_and(|id| {
                        !items.get(&id).is_some_and(|item| {
                            item.turn_id == turn.id
                                && matches!(
                                    &item.body,
                                    ash_core::ItemBody::Message {
                                        submission: Some(_),
                                        ..
                                    }
                                )
                        })
                    })
                {
                    return Err(InspectionError::Facts);
                }
            }
        }
    }
    for branch in &converted.branches {
        if branch
            .fork
            .is_some_and(|fork| !cursor(branch.session_id, fork))
        {
            return Err(InspectionError::Facts);
        }
        match &branch.head {
            Some(ConvertedHead::Fixed { cursor: value }) if !cursor(branch.session_id, *value) => {
                return Err(InspectionError::Facts)
            }
            Some(ConvertedHead::Running { turn_id })
                if !turns.get(turn_id).is_some_and(|turn| {
                    turn.session_id == branch.session_id
                        && matches!(turn.state, TurnState::Running { .. })
                }) =>
            {
                return Err(InspectionError::Facts)
            }
            _ => {}
        }
    }
    for reference in converted
        .references
        .values()
        .chain(converted.part_references.values())
    {
        let valid = match reference {
            Reference::Turn { target } => turns.get(&target.turn_id).is_some_and(|turn| turn.session_id == target.session_id),
            Reference::Item { target } => items.get(&target.item_id).is_some_and(|item| item.session_id == target.session_id && target.content_index.is_none_or(|index| matches!(&item.body, ash_core::ItemBody::Message {content, ..} if index < content.len() as u64))),
            Reference::Slice { session_id, cursor: value } => cursor(*session_id, *value),
            Reference::Selection { session_id, items: selected } => {
                let mut previous = None;
                !selected.is_empty() && selected.iter().all(|id| {
                    let Some(item) = items.get(id) else { return false; };
                    let follows = previous.is_none_or(|(turn, position)| turn == item.turn_id && position < item.position);
                    previous = Some((item.turn_id, item.position));
                    item.session_id == *session_id && follows
                        && matches!(&item.body, ash_core::ItemBody::Message { submission: Some(_), .. })
                })
            },
            Reference::Invocation { target } => turns.get(&target.turn_id).is_some_and(|turn| turn.session_id == target.session_id),
        };
        if !valid {
            return Err(InspectionError::Facts);
        }
    }
    Ok(())
}
