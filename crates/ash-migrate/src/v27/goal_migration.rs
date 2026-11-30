//! Goal facts converted for the isolated Turn/Item candidate, never scheduling grants.
use crate::legacy::{Delivery, Message, MessageRef};
use crate::{turn_migration::Converted, Goal, GoalRecord, GoalState, Session};
use ash_core::{AshError, InvocationRef, MessageId, Reference, SessionId};
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, AshError>;

fn invalid(session: SessionId, reason: &str) -> AshError {
    AshError::Config(format!("Goal migration: {session}: {reason}").into())
}

struct Facts<'a> {
    sessions: HashMap<SessionId, &'a Session>,
    messages: HashMap<MessageId, &'a Message>,
    converted: &'a Converted,
}
impl Facts<'_> {
    fn session(&self, id: SessionId) -> Result<&Session> {
        self.sessions
            .get(&id)
            .copied()
            .ok_or_else(|| invalid(id, "missing session"))
    }
    fn message(&self, reference: &MessageRef) -> Result<&Message> {
        let message = self
            .messages
            .get(&reference.message_id)
            .copied()
            .ok_or_else(|| invalid(reference.session_id, "missing referenced message"))?;
        if message.session_id != reference.session_id {
            return Err(invalid(
                reference.session_id,
                "reference message/session mismatch",
            ));
        }
        Ok(message)
    }
    fn provenance(&self, owner: SessionId, reference: &MessageRef) -> Result<Reference> {
        if reference.session_id != owner {
            return Err(invalid(
                owner,
                "operation source belongs to another session",
            ));
        }
        let message = self.message(reference)?;
        // Source calls may have finished or been cancelled since the Goal write.
        // They must still identify a real execution, never an input or a slice.
        self.converted.resolve(reference, message, true)?;
        let Reference::Turn { target } =
            self.converted
                .resolve(&message.reference(None), message, false)?
        else {
            return Err(invalid(owner, "operation source is not a real execution"));
        };
        Ok(match reference.part_id {
            Some(id) => Reference::Invocation {
                target: InvocationRef {
                    session_id: owner,
                    turn_id: target.turn_id,
                    tool_item_id: self.converted.tool_item_id(id)?,
                },
            },
            None => Reference::Turn { target },
        })
    }
    fn evidence(&self, owner: SessionId, reference: &MessageRef) -> Result<Reference> {
        let target = self.session(reference.session_id)?;
        if target.id != owner && (target.parent_id != Some(owner) || target.root_id != owner) {
            return Err(invalid(
                owner,
                "evidence is outside the root/direct-child domain",
            ));
        }
        let message = self.message(reference)?;
        if matches!(
            message.delivery(),
            Some(Delivery::Queued | Delivery::Withdrawn { .. })
        ) {
            return Err(invalid(owner, "evidence is not confirmed history"));
        }
        if let Some(id) = reference.part_id {
            if !message
                .parts
                .iter()
                .any(|part| part.id == id && part.is_confirmable())
            {
                return Err(invalid(owner, "evidence part is missing or unconfirmed"));
            }
        }
        self.converted.resolve(reference, message, false)
    }
    fn state(
        &self,
        owner: SessionId,
        state: GoalState<MessageRef>,
    ) -> Result<GoalState<Reference>> {
        Ok(match state {
            GoalState::Paused => GoalState::Paused,
            GoalState::Active => GoalState::Active,
            GoalState::Blocked { reason } => GoalState::Blocked { reason },
            GoalState::Completed { claim, evidence } => GoalState::Completed {
                claim,
                evidence: evidence
                    .iter()
                    .map(|reference| self.evidence(owner, reference))
                    .collect::<Result<_>>()?,
            },
        })
    }
}

pub(crate) fn convert(
    records: Vec<GoalRecord<MessageRef>>,
    sessions: &[Session],
    messages: &[Message],
    converted: &Converted,
) -> Result<Vec<GoalRecord<Reference>>> {
    let facts = Facts {
        sessions: sessions
            .iter()
            .map(|session| (session.id, session))
            .collect(),
        messages: messages
            .iter()
            .map(|message| (message.id, message))
            .collect(),
        converted,
    };
    if facts.sessions.len() != sessions.len() || facts.messages.len() != messages.len() {
        return Err(AshError::Config(
            "Goal migration: duplicate source identity".into(),
        ));
    }
    let mut owners = HashSet::new();
    records
        .into_iter()
        .map(|record| {
            let owner = facts.session(record.session_id)?;
            if owner.parent_id.is_some() || owner.root_id != owner.id || !owners.insert(owner.id) {
                return Err(invalid(owner.id, "Goal owner is not a unique root"));
            }
            let goal = record
                .goal
                .map(|goal| -> Result<Goal<Reference>> {
                    Ok(Goal {
                        content: goal.content,
                        progress: goal.progress,
                        state: facts.state(owner.id, goal.state)?,
                    })
                })
                .transpose()?;
            let updated_by = record
                .updated_by
                .as_ref()
                .map(|reference| facts.provenance(owner.id, reference))
                .transpose()?;
            Ok(GoalRecord {
                session_id: owner.id,
                revision: record.revision,
                goal,
                updated_by,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::MessageResult;
    use crate::legacy::{Branch, MessageExecution, MessageState, PartRef};
    use crate::legacy::{Part, PartBody};
    use ash_core::{
        BranchId, Input, ItemId, ItemRef, PartId, ProjectId, QueueOrder, TurnCursor, TurnId, Usage,
    };

    fn session(parent: Option<&Session>) -> Session {
        let id = SessionId::new();
        Session {
            id,
            project_id: parent.map_or_else(ProjectId::new, |parent| parent.project_id),
            parent_id: parent.map(|parent| parent.id),
            root_id: parent.map_or(id, |parent| parent.root_id),
            selected_branch_id: BranchId::new(),
            name: "fixture".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture"), None, None),
            archived: false,
            revision: 1,
            origin: None,
            created_at: "2026-11-16T00:00:00Z".into(),
            updated_at: "2026-11-16T00:00:00Z".into(),
        }
    }
    fn executed(session: &Session, parts: Vec<Part>) -> (Message, Message) {
        let mut branch = Branch::root(session.selected_branch_id, session.id);
        let mut first = input(session, "first", 1);
        let mut execution = branch
            .claim(&mut first, MessageId::new(), "2026-11-16T00:00:00Z".into())
            .unwrap();
        execution.parts = parts;
        execution
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        (first, execution)
    }
    fn input(session: &Session, text: &str, order: u64) -> Message {
        Message::input(
            MessageId::new(),
            session.id,
            session.selected_branch_id,
            Input::user(text),
            QueueOrder(order),
            "2026-11-16T00:00:00Z".into(),
        )
    }
    fn record(session: &Session, state: GoalState<MessageRef>) -> GoalRecord<MessageRef> {
        GoalRecord {
            session_id: session.id,
            revision: 9,
            updated_by: None,
            goal: Some(Goal {
                content: "preserved goal content".into(),
                progress: "recorded progress".into(),
                state,
            }),
        }
    }
    fn convert_facts(messages: &[Message]) -> Converted {
        crate::turn_migration::convert(messages, []).unwrap()
    }
    #[test]
    fn preserves_revisions_tombstones_text_and_every_state_without_scheduling() {
        let states = vec![
            GoalState::Paused,
            GoalState::Active,
            GoalState::Blocked {
                reason: "exact reason".into(),
            },
            GoalState::Completed {
                claim: "attributed claim".into(),
                evidence: vec![],
            },
        ];
        let mut sessions = vec![];
        let mut records = vec![];
        for state in states {
            let owner = session(None);
            records.push(record(&owner, state));
            sessions.push(owner);
        }
        let owner = session(None);
        records.push(GoalRecord {
            session_id: owner.id,
            revision: 23,
            goal: None,
            updated_by: None,
        });
        sessions.push(owner);
        let before = serde_json::to_value(&records).unwrap();
        let facts = convert_facts(&[]);
        let converted = convert(records, &sessions, &[], &facts).unwrap();
        assert_eq!(serde_json::to_value(&converted).unwrap(), before);
        assert!(facts.turns.is_empty());
        assert!(facts.items.is_empty());
    }
    #[test]
    fn missing_tool_provenance_survives_termination_but_never_becomes_completion_evidence() {
        let owner = session(None);
        let (first, execution) = executed(&owner, vec![]);
        let source = execution.reference(Some(PartId::new()));
        let messages = vec![first, execution.clone()];
        let facts = convert_facts(&messages);
        let mut original = record(&owner, GoalState::Active);
        original.updated_by = Some(source.clone());
        let converted = convert(
            vec![original.clone()],
            std::slice::from_ref(&owner),
            &messages,
            &facts,
        )
        .unwrap();
        assert_eq!(
            converted[0].updated_by,
            Some(Reference::Invocation {
                target: InvocationRef {
                    session_id: owner.id,
                    turn_id: uuid::Uuid::from(execution.id).into(),
                    tool_item_id: uuid::Uuid::from(source.part_id.unwrap()).into(),
                }
            })
        );
        assert_eq!(converted[0].revision, original.revision);
        let tombstone = GoalRecord {
            goal: None,
            ..original.clone()
        };
        let cleared = convert(
            vec![tombstone],
            std::slice::from_ref(&owner),
            &messages,
            &facts,
        )
        .unwrap();
        assert!(cleared[0].goal.is_none());
        assert_eq!(cleared[0].updated_by, converted[0].updated_by);
        assert_eq!(cleared[0].revision, original.revision);
        assert!(facts
            .items
            .iter()
            .all(|item| item.id != ItemId::from(uuid::Uuid::from(source.part_id.unwrap()))));
        original.goal.as_mut().unwrap().state = GoalState::Completed {
            claim: "not confirmed".into(),
            evidence: vec![source],
        };
        let error = convert(vec![original], &[owner], &messages, &facts)
            .unwrap_err()
            .to_string();
        assert!(error.contains("missing or unconfirmed"));
    }
    #[test]
    fn completion_preserves_exact_content_receipt_selection_preserved_slice_and_child_evidence() {
        let owner = session(None);
        let child = session(Some(&owner));
        let before = Part::text("before the batch");
        let mut receipt = Part::new(PartBody::Received { input_ids: vec![] });
        let (mut first, mut execution) = executed(&owner, vec![]);
        first.parts.push(Part::new(PartBody::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
            alt: Some("input image".into()),
        }));
        let mut earlier = input(&owner, "earlier supplement", 2);
        let mut later = input(&owner, "later supplement", 3);
        for message in [&mut earlier, &mut later] {
            message
                .consume(PartRef {
                    session_id: owner.id,
                    message_id: execution.id,
                    part_id: receipt.id,
                })
                .unwrap();
        }
        receipt.body = PartBody::Received {
            input_ids: vec![earlier.id, later.id],
        };
        execution.parts = vec![
            before.clone(),
            receipt.clone(),
            Part::text("later output outside the prefix"),
        ];
        let mut prefix = execution.clone();
        prefix.id = MessageId::new();
        prefix.branch_id = BranchId::new();
        prefix.parts = vec![
            Part::text("before the batch"),
            Part::new(PartBody::Received {
                input_ids: vec![earlier.id],
            }),
        ];
        prefix.state = MessageState::Assistant {
            execution: MessageExecution::Finished {
                started_at: "2026-11-16T00:00:02Z".into(),
                finished_at: "2026-11-16T00:00:02Z".into(),
                result: MessageResult::Preserved,
                usage: Usage::default(),
            },
        };
        let child_part = Part::text("child confirmed output");
        let (child_first, child_execution) = executed(&child, vec![child_part.clone()]);
        let evidence = vec![
            first.reference(Some(first.parts[1].id)),
            execution.reference(Some(receipt.id)),
            prefix.reference(None),
            prefix.reference(Some(prefix.parts[1].id)),
            child_execution.reference(Some(child_part.id)),
        ];
        let messages = vec![
            first.clone(),
            execution.clone(),
            earlier.clone(),
            later.clone(),
            prefix.clone(),
            child_first,
            child_execution,
        ];
        let facts = convert_facts(&messages);
        let original = record(
            &owner,
            GoalState::Completed {
                claim: "only the selected facts".into(),
                evidence,
            },
        );
        let result = convert(
            vec![original],
            &[owner.clone(), child.clone()],
            &messages,
            &facts,
        )
        .unwrap();
        let GoalState::Completed { evidence, .. } = &result[0].goal.as_ref().unwrap().state else {
            panic!("completion state lost");
        };
        let earlier_id = ItemId::from(uuid::Uuid::from(earlier.id));
        let later_id = ItemId::from(uuid::Uuid::from(later.id));
        assert_eq!(
            evidence,
            &vec![
                Reference::Item {
                    target: ItemRef {
                        session_id: owner.id,
                        item_id: uuid::Uuid::from(first.id).into(),
                        content_index: Some(1)
                    }
                },
                Reference::Selection {
                    session_id: owner.id,
                    items: vec![earlier_id, later_id]
                },
                Reference::Slice {
                    session_id: owner.id,
                    cursor: TurnCursor::ThroughItem {
                        turn_id: TurnId::from(uuid::Uuid::from(execution.id)),
                        item_id: earlier_id
                    }
                },
                Reference::Selection {
                    session_id: owner.id,
                    items: vec![earlier_id]
                },
                Reference::Item {
                    target: ItemRef {
                        session_id: child.id,
                        item_id: uuid::Uuid::from(child_part.id).into(),
                        content_index: None
                    }
                },
            ]
        );
        let encoded = serde_json::to_vec(&result).unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<GoalRecord<Reference>>>(&encoded).unwrap(),
            result
        );
    }
    #[test]
    fn rejects_out_of_domain_unconfirmed_or_misattributed_evidence_and_nonroot_goals() {
        let owner = session(None);
        let child = session(Some(&owner));
        let grandchild = session(Some(&child));
        let unrelated = session(None);
        let root_part = Part::text("root");
        let (root_first, root_execution) = executed(&owner, vec![root_part.clone()]);
        let child_part = Part::text("child");
        let (child_first, child_execution) = executed(&child, vec![child_part.clone()]);
        let (grand_first, grand_execution) = executed(&grandchild, vec![]);
        let (other_first, other_execution) = executed(&unrelated, vec![]);
        let queued = input(&owner, "private queued body", 2);
        let mut withdrawn = input(&owner, "withdrawn", 3);
        withdrawn.withdraw("2026-11-16T00:00:02Z".into()).unwrap();
        let invalid_refs = vec![
            grand_execution.reference(None),
            other_execution.reference(None),
            MessageRef {
                session_id: owner.id,
                message_id: child_execution.id,
                part_id: Some(child_part.id),
            },
            root_execution.reference(Some(child_part.id)),
            queued.reference(None),
            withdrawn.reference(None),
        ];
        let messages = vec![
            root_first,
            root_execution,
            child_first,
            child_execution,
            grand_first,
            grand_execution,
            other_first,
            other_execution,
            queued,
            withdrawn,
        ];
        let sessions = vec![owner.clone(), child.clone(), grandchild, unrelated];
        let facts = convert_facts(&messages);
        for reference in invalid_refs {
            let error = convert(
                vec![record(
                    &owner,
                    GoalState::Completed {
                        claim: "private claim".into(),
                        evidence: vec![reference],
                    },
                )],
                &sessions,
                &messages,
                &facts,
            )
            .unwrap_err()
            .to_string();
            assert!(!error.contains("private claim"));
            assert!(!error.contains("private queued body"));
        }
        assert!(convert(
            vec![record(&child, GoalState::Paused)],
            &sessions,
            &messages,
            &facts
        )
        .is_err());
        let duplicate = record(&owner, GoalState::Paused);
        assert!(convert(
            vec![duplicate.clone(), duplicate],
            &sessions,
            &messages,
            &facts
        )
        .is_err());
    }
    #[test]
    fn invocation_keeps_its_execution_and_rejects_an_existing_part_owned_by_another_message() {
        let owner = session(None);
        let tool = Part::new(PartBody::Tool {
            call_id: ash_core::ToolCallId::new(),
            name: "update_goal".into(),
            preview: Box::default(),
            progress: ash_core::ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Ok("updated".into()),
            },
        });
        let (first, execution) = executed(&owner, vec![tool.clone()]);
        let messages = vec![first.clone(), execution.clone()];
        let facts = convert_facts(&messages);
        let mut source = record(&owner, GoalState::Paused);
        source.updated_by = Some(execution.reference(Some(tool.id)));
        let converted = convert(
            vec![source.clone()],
            std::slice::from_ref(&owner),
            &messages,
            &facts,
        )
        .unwrap();
        assert!(
            matches!(&converted[0].updated_by, Some(Reference::Invocation { target }) if target.turn_id == TurnId::from(uuid::Uuid::from(execution.id)) && target.tool_item_id == ItemId::from(uuid::Uuid::from(tool.id)))
        );
        source.updated_by = Some(execution.reference(Some(first.parts[0].id)));
        assert!(convert(
            vec![source.clone()],
            std::slice::from_ref(&owner),
            &messages,
            &facts
        )
        .is_err());
        source.updated_by = Some(first.reference(None));
        assert!(convert(
            vec![source.clone()],
            std::slice::from_ref(&owner),
            &messages,
            &facts
        )
        .is_err());
        source.updated_by.as_mut().unwrap().session_id = SessionId::new();
        assert!(convert(vec![source], &[owner], &messages, &facts).is_err());
    }
}
