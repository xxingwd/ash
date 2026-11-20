//! Branch metadata conversion. A provider invalidation boundary is not a history cursor.
use crate::legacy::{Branch, Message};
use crate::turn_migration::{Converted, ConvertedHead};
use ash_core::{
    AshError, BranchId, MessageId, ProviderBoundary, QueueOrder, Reference, TurnBranch, TurnCursor,
    TurnHead,
};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub(crate) struct BranchMetadata {
    pub id: BranchId,
    pub request: serde_json::Value,
    pub provider_floor: i64,
    pub next_queue: u64,
}

fn invalid() -> AshError {
    AshError::Config(
        "branch migration could not prove original history or submission metadata".into(),
    )
}

pub(crate) fn convert(
    branches: &[Branch],
    metadata: &[BranchMetadata],
    messages: &[Message],
    message_metadata: &[(MessageId, Option<i64>, Option<MessageId>)],
    converted: &Converted,
) -> Result<Vec<TurnBranch>, AshError> {
    let facts: HashMap<_, _> = messages
        .iter()
        .map(|message| (message.id, message))
        .collect();
    let depths: HashMap<_, _> = message_metadata
        .iter()
        .map(|(id, depth, _)| (*id, *depth))
        .collect();
    let raw: HashMap<_, _> = metadata.iter().map(|branch| (branch.id, branch)).collect();
    let mapped: HashMap<_, _> = converted
        .branches
        .iter()
        .map(|branch| (branch.id, branch))
        .collect();
    let item_owners: HashMap<_, _> = converted
        .items
        .iter()
        .map(|item| (item.id, item.turn_id))
        .collect();
    if facts.len() != messages.len()
        || depths.len() != message_metadata.len()
        || facts.len() != depths.len()
        || raw.len() != metadata.len()
        || raw.len() != branches.len()
        || mapped.len() != branches.len()
    {
        return Err(invalid());
    }
    let mut queue_max = HashMap::<BranchId, u64>::new();
    for message in messages {
        if let crate::legacy::MessageState::Input {
            order: queue_order, ..
        } = &message.state
        {
            queue_max
                .entry(message.branch_id)
                .and_modify(|order| *order = (*order).max(queue_order.0))
                .or_insert(queue_order.0);
        }
    }
    let mut seen = HashSet::new();
    branches
        .iter()
        .map(|branch| {
            if !seen.insert(branch.id) {
                return Err(invalid());
            }
            let raw = raw.get(&branch.id).ok_or_else(invalid)?;
            let mapped = mapped.get(&branch.id).ok_or_else(invalid)?;
            if mapped.session_id != branch.session_id
                || raw.next_queue == 0
                || raw.next_queue <= queue_max.get(&branch.id).copied().unwrap_or(0)
                || raw.provider_floor < -1
            {
                return Err(invalid());
            }
            let mut path = HashSet::new();
            let mut current = branch.head_message_id;
            let mut boundary = None;
            let mut child_depth = None;
            while let Some(id) = current {
                if !path.insert(id) {
                    return Err(invalid());
                }
                let message = facts.get(&id).ok_or_else(invalid)?;
                let depth = depths.get(&id).copied().flatten().ok_or_else(invalid)?;
                if message.session_id != branch.session_id
                    || depth < 0
                    || child_depth.is_some_and(|child| child != depth + 1)
                {
                    return Err(invalid());
                }
                if depth == raw.provider_floor {
                    let reference = converted.references.get(&id).ok_or_else(invalid)?;
                    boundary = Some(match reference {
                        Reference::Turn { target } => ProviderBoundary::ThroughTurn {
                            turn_id: target.turn_id,
                        },
                        Reference::Item { target } => ProviderBoundary::ThroughItem {
                            turn_id: *item_owners.get(&target.item_id).ok_or_else(invalid)?,
                            item_id: target.item_id,
                        },
                        Reference::Slice {
                            cursor: TurnCursor::ThroughItem { turn_id, item_id },
                            ..
                        } => ProviderBoundary::ThroughItem {
                            turn_id: *turn_id,
                            item_id: *item_id,
                        },
                        Reference::Slice {
                            cursor: TurnCursor::EndOfTurn { turn_id },
                            ..
                        } => ProviderBoundary::ThroughTurn { turn_id: *turn_id },
                        _ => return Err(invalid()),
                    });
                }
                if message.parent_id.is_none() && depth != 0 {
                    return Err(invalid());
                }
                child_depth = Some(depth);
                current = message.parent_id;
            }
            if (raw.provider_floor >= 0 && boundary.is_none())
                || branch.fork_message_id.is_some_and(|id| !path.contains(&id))
            {
                return Err(invalid());
            }
            Ok(TurnBranch {
                id: branch.id,
                session_id: branch.session_id,
                fork: mapped.fork,
                head: mapped.head.as_ref().map(|head| match head {
                    ConvertedHead::Running { turn_id } => TurnHead::Running { turn_id: *turn_id },
                    ConvertedHead::Fixed { cursor } => TurnHead::Fixed { cursor: *cursor },
                }),
                request: raw.request.clone(),
                provider_floor: boundary,
                next_queue: QueueOrder(raw.next_queue),
            })
        })
        .collect()
}
