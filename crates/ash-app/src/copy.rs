//! Identity mapping belongs to Copy only. Fork never copies a record.
use ash_core::{
    Branch, BranchId, Delivery, Message, MessageId, MessageRef, MessageState, PartBody, PartId,
    SessionId,
};
use std::collections::HashMap;
pub(crate) struct CopiedHistory {
    pub branches: Vec<Branch>,
    pub messages: Vec<Message>,
    pub branch_ids: HashMap<BranchId, BranchId>,
    pub message_ids: HashMap<MessageId, MessageId>,
}
pub(crate) fn history(
    source: SessionId,
    destination: SessionId,
    branches: Vec<Branch>,
    messages: Vec<Message>,
) -> CopiedHistory {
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
            for r in m.reply_to.iter_mut().chain(match &mut m.state {
                MessageState::Input { origin, .. } => origin.source_mut(),
                _ => None,
            }) {
                reference(r);
            }
            match &mut m.state {
                MessageState::Input {
                    delivery: Delivery::Claimed { by },
                    ..
                } => *by = message_ids[by],
                MessageState::Input {
                    delivery: Delivery::Consumed { by },
                    ..
                } => reference(by),
                _ => {}
            }
            for p in &mut m.parts {
                p.id = part_ids[&p.id];
                p.provider = None;
                if let PartBody::Tool { preview, .. } = &mut p.body {
                    if let Some(ash_core::ToolResource::Session { session_id }) =
                        &mut preview.resource
                    {
                        if *session_id == source {
                            *session_id = destination;
                        }
                    }
                }
                match &mut p.body {
                    PartBody::Received { input_ids } => {
                        for id in input_ids {
                            *id = message_ids[id];
                        }
                    }
                    PartBody::Summary {
                        progress:
                            ash_core::SummaryProgress::Finished {
                                covered_through,
                                covered_part,
                                ..
                            },
                    } => {
                        *covered_through = message_ids[covered_through];
                        *covered_part = covered_part.map(|id| part_ids[&id]);
                    }
                    PartBody::ContextBaseline { values } => {
                        for update in values {
                            remap_context(update, source, destination);
                        }
                    }
                    PartBody::Context { update } => remap_context(update, source, destination),
                    _ => {}
                }
            }
            m
        })
        .collect();
    CopiedHistory {
        branches,
        messages,
        branch_ids,
        message_ids,
    }
}

fn remap_context(update: &mut ash_core::ContextUpdate, source: SessionId, destination: SessionId) {
    if let ash_core::ContextUpdate::Agents { agents } = update {
        for agent in agents {
            if agent.session_id == source {
                agent.session_id = destination;
            }
            if agent.parent_id == Some(source) {
                agent.parent_id = Some(destination);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{AgentSummary, ContextUpdate, Part, QueueOrder};

    #[test]
    fn copy_remaps_agents_in_context_baseline() {
        let source = SessionId::new();
        let destination = SessionId::new();
        let branch_id = BranchId::new();
        let mut message = Message::input(
            MessageId::new(),
            source,
            branch_id,
            "hello".into(),
            QueueOrder(1),
            String::new(),
        );
        message.parts.push(Part::new(PartBody::ContextBaseline {
            values: vec![ContextUpdate::Agents {
                agents: vec![AgentSummary {
                    session_id: source,
                    parent_id: Some(source),
                    name: "agent".into(),
                    running: false,
                    queued: 0,
                }],
            }],
        }));
        let copied = history(
            source,
            destination,
            vec![Branch::root(branch_id, source)],
            vec![message],
        );
        let PartBody::ContextBaseline { values } = &copied.messages[0].parts.last().unwrap().body
        else {
            panic!("expected baseline");
        };
        let ContextUpdate::Agents { agents } = &values[0] else {
            panic!("expected agents");
        };
        assert_eq!(agents[0].session_id, destination);
        assert_eq!(agents[0].parent_id, Some(destination));
    }
}
