//! Copy maps identities across sessions. Ordinary Fork shares records; Edit may preserve a prefix.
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
                } => {
                    by.session_id = destination;
                    by.message_id = message_ids[&by.message_id];
                    by.part_id = part_ids[&by.part_id];
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ContextRecord, ContextUpdate, InstructionFile, Part, QueueOrder};

    #[test]
    fn copy_preserves_context_baseline_and_historical_text() {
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
        let values = vec![ContextRecord::new(ContextUpdate::Instructions {
            files: vec![InstructionFile {
                path: "/past/AGENTS.md".into(),
                body: "historical instructions".into(),
            }],
        })];
        let system = ash_core::render_system(&values);
        let historical = format!("Historical snapshot of {source}");
        message.parts.push(Part::text(historical.clone()));
        message.parts.push(Part::new(PartBody::ContextBaseline {
            values: values.clone(),
            system: system.clone(),
        }));
        let original_id = message.id;
        let copied = history(
            source,
            destination,
            vec![Branch::root(branch_id, source)],
            vec![message],
        );
        assert_eq!(copied.message_ids[&original_id], copied.messages[0].id);
        assert_ne!(copied.messages[0].id, original_id);
        assert_eq!(
            copied.messages[0].parts[1].body,
            PartBody::Text { text: historical }
        );
        assert_eq!(
            copied.messages[0].parts.last().unwrap().body,
            PartBody::ContextBaseline { values, system }
        );
    }
}
