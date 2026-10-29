//! Identity mapping belongs to Copy only. Fork never copies a record.
use ash_core::{
    Branch, BranchId, Delivery, Message, MessageId, MessageRef, MessageState, PartBody, PartId,
    SessionId, ToolProgress,
};
use std::collections::HashMap;
pub(crate) fn history(
    source: SessionId,
    destination: SessionId,
    branches: Vec<Branch>,
    messages: Vec<Message>,
) -> (Vec<Branch>, Vec<Message>, HashMap<BranchId, BranchId>) {
    let branch_ids: HashMap<_, _> = branches.iter().map(|b| (b.id, BranchId::new())).collect();
    let message_ids: HashMap<_, _> = messages.iter().map(|m| (m.id, MessageId::new())).collect();
    let part_ids: HashMap<_, _> = messages
        .iter()
        .flat_map(|m| m.parts.iter().map(|p| (p.id, PartId::new())))
        .collect();
    let reference = |r: &mut MessageRef| {
        if r.session_id == source {
            if let Some(id) = message_ids.get(&r.message_id) {
                r.session_id = destination;
                r.message_id = *id;
                r.part_id = r.part_id.map(|p| part_ids.get(&p).copied().unwrap_or(p));
            }
        }
    };
    let branches = branches
        .into_iter()
        .map(|mut b| {
            b.id = branch_ids[&b.id];
            b.session_id = destination;
            b.fork_message_id = b.fork_message_id.map(|id| message_ids[&id]);
            b.head_message_id = b.head_message_id.map(|id| message_ids[&id]);
            b
        })
        .collect();
    let messages = messages
        .into_iter()
        .map(|mut m| {
            m.id = message_ids[&m.id];
            m.session_id = destination;
            m.branch_id = branch_ids[&m.branch_id];
            m.parent_id = m.parent_id.map(|id| message_ids[&id]);
            for r in m.reply_to.iter_mut().chain(m.source.iter_mut()) {
                reference(r);
            }
            match &mut m.state {
                MessageState::User {
                    delivery: Delivery::Claimed { by },
                    ..
                } => *by = message_ids[by],
                MessageState::User {
                    delivery: Delivery::Consumed { by },
                    ..
                } => reference(by),
                _ => {}
            }
            for p in &mut m.parts {
                p.id = part_ids[&p.id];
                p.provider = None;
                match &mut p.body {
                    PartBody::Summary {
                        progress:
                            ash_core::SummaryProgress::Finished {
                                covered_through, ..
                            },
                    } => *covered_through = message_ids[covered_through],
                    PartBody::Tool {
                        progress:
                            ToolProgress::Finished {
                                result: Ok(output), ..
                            },
                        ..
                    } => {
                        for received in &mut output.messages {
                            if let Some(id) = message_ids.get(&received.message_id) {
                                received.message_id = *id;
                            }
                            if received.session_id == source {
                                received.session_id = destination;
                            }
                        }
                    }
                    _ => {}
                }
            }
            m
        })
        .collect();
    (branches, messages, branch_ids)
}
