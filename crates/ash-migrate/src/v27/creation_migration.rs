//! Existing agent-creation identities, converted without replay or new authority.
use crate::legacy::{InputOrigin, Message, MessageRef};
use crate::{
    operation_migration::TargetOperation,
    operations::{HostAction, OperationId, OperationReceipt},
    turn_migration::Converted,
    Session,
};
use ash_core::{
    AshError, InputMode, InvocationRef, ItemId, ItemRef, MessageId, PartId, Reference, SessionId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, AshError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceCreation {
    pub session_id: SessionId,
    pub source_session: SessionId,
    pub source_part: Option<PartId>,
    pub input_id: Option<MessageId>,
    pub request: Value,
    pub source_operation: Option<OperationId>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CreationSource {
    Tool {
        invocation: InvocationRef,
    },
    Host {
        operation_id: OperationId,
        source: ItemRef,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TargetCreation {
    pub session_id: SessionId,
    pub source_session: SessionId,
    pub source: CreationSource,
    pub input_id: ItemId,
    /// Historical retry fingerprint; it is not rewritten as a new request DTO.
    pub request: Value,
}

fn invalid(child: SessionId, reason: &str) -> AshError {
    AshError::Config(format!("Creation migration: {child}: {reason}").into())
}
struct Facts<'a> {
    sessions: HashMap<SessionId, &'a Session>,
    messages: HashMap<MessageId, &'a Message>,
    operations: HashMap<(SessionId, uuid::Uuid), &'a TargetOperation>,
    converted: &'a Converted,
}
impl Facts<'_> {
    fn message(&self, child: SessionId, id: MessageId) -> Result<&Message> {
        self.messages
            .get(&id)
            .copied()
            .ok_or_else(|| invalid(child, "missing canonical creation message; unsupported"))
    }
    fn source(
        &self,
        record: &SourceCreation,
        origin: &MessageRef,
        initial: &Message,
        initial_item: ItemId,
    ) -> Result<CreationSource> {
        if origin.session_id != record.source_session {
            return Err(invalid(
                record.session_id,
                "initial input provenance belongs to another owner",
            ));
        }
        let message = self.message(record.session_id, origin.message_id)?;
        let resolved = self.converted.resolve(origin, message, true)?;
        match (record.source_part, record.source_operation) {
            (Some(part), None) => {
                let identity = uuid::Uuid::from(part);
                // Older tools accepted caller-supplied child and request IDs.
                let legacy_ids = record.request.get("reply_mode").is_some()
                    && initial.input_mode() == Some(InputMode::Steer);
                if origin.part_id != Some(part)
                    || (!legacy_ids
                        && (uuid::Uuid::from(record.session_id) != identity
                            || record.input_id != Some(MessageId::from(identity))))
                {
                    return Err(invalid(
                        record.session_id,
                        "tool creation identities or provenance do not match",
                    ));
                }
                let Reference::Turn { target } =
                    self.converted
                        .resolve(&message.reference(None), message, false)?
                else {
                    return Err(invalid(
                        record.session_id,
                        "tool creation source is not a real execution",
                    ));
                };
                let tool_item_id = match resolved {
                    Reference::Item { target } if target.content_index.is_none() => target.item_id,
                    Reference::Invocation { target } => target.tool_item_id,
                    _ => {
                        return Err(invalid(
                            record.session_id,
                            "tool source did not map to an exact invocation Item",
                        ))
                    }
                };
                Ok(CreationSource::Tool {
                    invocation: InvocationRef {
                        session_id: record.source_session,
                        turn_id: target.turn_id,
                        tool_item_id,
                    },
                })
            }
            (None, Some(id)) => {
                if origin.part_id.is_some() {
                    return Err(invalid(
                        record.session_id,
                        "host creation source is not a whole input",
                    ));
                }
                let operation = self
                    .operations
                    .get(&(record.source_session, id.0))
                    .copied()
                    .ok_or_else(|| {
                        invalid(
                            record.session_id,
                            "missing host creation operation; unsupported",
                        )
                    })?;
                let request = match &operation.request.action {
                    HostAction::Create(request) | HostAction::CreateInWorkspace { request, .. } => {
                        request
                    }
                    _ => {
                        return Err(invalid(
                            record.session_id,
                            "host operation is not a creation",
                        ))
                    }
                };
                let Reference::Item { target: source } =
                    self.converted.resolve(origin, message, false)?
                else {
                    return Err(invalid(
                        record.session_id,
                        "host source did not map to an input Item",
                    ));
                };
                if message.delivery().is_none()
                    || source.content_index.is_some()
                    || operation.owner_session != record.source_session
                    || operation.operation_id != id
                    || operation.request.id != id
                    || operation.request.source != source
                    || !matches!(&operation.receipt, OperationReceipt::Input(receipt) if receipt.agent_id == record.session_id && receipt.input_item_id == initial_item)
                    || serde_json::to_value(request).map_err(|_| {
                        invalid(record.session_id, "could not encode host fingerprint")
                    })? != record.request
                {
                    return Err(invalid(
                        record.session_id,
                        "host creation receipt, source or fingerprint mismatch",
                    ));
                }
                Ok(CreationSource::Host {
                    operation_id: id,
                    source,
                })
            }
            _ => Err(invalid(
                record.session_id,
                "creation must have exactly one source identity",
            )),
        }
    }
    fn convert(&self, record: SourceCreation) -> Result<TargetCreation> {
        let child = self
            .sessions
            .get(&record.session_id)
            .copied()
            .ok_or_else(|| invalid(record.session_id, "missing child session"))?;
        let owner = self
            .sessions
            .get(&record.source_session)
            .copied()
            .ok_or_else(|| invalid(record.session_id, "missing source session"))?;
        if owner.parent_id.is_some()
            || owner.root_id != owner.id
            || child.parent_id != Some(owner.id)
            || child.root_id != owner.id
        {
            return Err(invalid(
                record.session_id,
                "creation is not rooted in its direct owner",
            ));
        }
        let id = record.input_id.ok_or_else(|| {
            invalid(
                record.session_id,
                "legacy creation lacks a provable initial input; unsupported",
            )
        })?;
        let initial = self.message(record.session_id, id)?;
        // Schema 17 converted historical active inputs, including tool-created
        // first tasks, to Steer. Preserve the stored mode when the ledger proves identity.
        let valid_mode = match initial.input_mode() {
            Some(InputMode::Followup) => true,
            Some(InputMode::Steer) => record.source_part.is_some(),
            _ => false,
        };
        if initial.session_id != child.id || !valid_mode {
            return Err(invalid(
                record.session_id,
                "initial input belongs to another child or submission mode",
            ));
        }
        let Some(InputOrigin::Agent { source: origin }) = initial.origin() else {
            return Err(invalid(
                record.session_id,
                "initial input has no canonical Agent provenance",
            ));
        };
        let Reference::Item { target } =
            self.converted
                .resolve(&initial.reference(None), initial, false)?
        else {
            return Err(invalid(
                record.session_id,
                "initial input did not map to an Item",
            ));
        };
        if target.content_index.is_some() {
            return Err(invalid(
                record.session_id,
                "initial input was narrowed to Content",
            ));
        }
        let source = self.source(&record, origin, initial, target.item_id)?;
        Ok(TargetCreation {
            session_id: child.id,
            source_session: owner.id,
            source,
            input_id: target.item_id,
            request: record.request,
        })
    }
}

pub(crate) fn convert(
    records: Vec<SourceCreation>,
    sessions: &[Session],
    messages: &[Message],
    converted: &Converted,
    operations: &[TargetOperation],
) -> Result<Vec<TargetCreation>> {
    let facts = Facts {
        sessions: sessions
            .iter()
            .map(|session| (session.id, session))
            .collect(),
        messages: messages
            .iter()
            .map(|message| (message.id, message))
            .collect(),
        operations: operations
            .iter()
            .map(|operation| {
                (
                    (operation.owner_session, operation.operation_id.0),
                    operation,
                )
            })
            .collect(),
        converted,
    };
    if facts.sessions.len() != sessions.len()
        || facts.messages.len() != messages.len()
        || facts.operations.len() != operations.len()
    {
        return Err(AshError::Config(
            "Creation migration: duplicate source identity".into(),
        ));
    }
    let mut children = HashSet::new();
    let mut tools = HashSet::new();
    let mut hosts = HashSet::new();
    records
        .into_iter()
        .map(|record| {
            if !children.insert(record.session_id)
                || record
                    .source_part
                    .is_some_and(|part| !tools.insert((record.source_session, part)))
                || record
                    .source_operation
                    .is_some_and(|id| !hosts.insert((record.source_session, id.0)))
            {
                return Err(invalid(record.session_id, "duplicate creation identity"));
            }
            facts.convert(record)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::MessageResult;
    use crate::legacy::{Branch, MessageState};
    use crate::{
        operation_migration::{self, SourceAgentReceipt, SourceOperation, SourceReceipt},
        operations::{CreateAgent, HostOperation},
    };
    use ash_core::{BranchId, Input, ProjectId, QueueOrder, Usage};

    fn session(parent: Option<&Session>, id: SessionId) -> Session {
        Session {
            id,
            parent_id: parent.map(|parent| parent.id),
            root_id: parent.map_or(id, |parent| parent.root_id),
            project_id: parent.map_or_else(ProjectId::new, |parent| parent.project_id),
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
    fn input(session: &Session, id: MessageId, body: Input) -> Message {
        Message::input(
            id,
            session.id,
            session.selected_branch_id,
            body,
            QueueOrder(1),
            "2026-11-16T00:00:00Z".into(),
        )
    }
    fn tool() -> (Vec<Session>, Vec<Message>, SourceCreation) {
        let owner = session(None, SessionId::new());
        let part = PartId::new();
        let child = session(Some(&owner), uuid::Uuid::from(part).into());
        let mut branch = Branch::root(owner.selected_branch_id, owner.id);
        let mut trigger = input(&owner, MessageId::new(), "trigger".into());
        let mut execution = branch
            .claim(
                &mut trigger,
                MessageId::new(),
                "2026-11-16T00:00:00Z".into(),
            )
            .unwrap();
        execution
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let mut initial = input(
            &child,
            uuid::Uuid::from(part).into(),
            "original task".into(),
        );
        if let MessageState::Input { origin, .. } = &mut initial.state {
            *origin = InputOrigin::Agent {
                source: execution.reference(Some(part)),
            };
        }
        let record = SourceCreation {
            session_id: child.id,
            source_session: owner.id,
            source_part: Some(part),
            input_id: Some(initial.id),
            request: serde_json::json!({"frozen":[null,{"request_id":"old-id-kept-exact"}]}),
            source_operation: None,
        };
        (
            vec![owner, child],
            vec![trigger, execution, initial],
            record,
        )
    }
    fn host() -> (
        Vec<Session>,
        Vec<Message>,
        SourceCreation,
        Vec<TargetOperation>,
    ) {
        let owner = session(None, SessionId::new());
        let source = input(&owner, MessageId::new(), "accepted source".into());
        let request = CreateAgent {
            name: " original name ".into(),
            input: "original task".into(),
            profile: None,
            request_id: None,
        };
        let fingerprint = serde_json::to_value(&request).unwrap();
        let operation = HostOperation {
            id: OperationId::new(),
            source: source.reference(None),
            action: HostAction::CreateInWorkspace {
                request,
                workspace: ProjectId::new(),
            },
        };
        let child = session(
            Some(&owner),
            operation_migration::source_identity(&operation, "child").into(),
        );
        let mut initial = input(
            &child,
            operation_migration::source_identity(&operation, "input").into(),
            "original task".into(),
        );
        if let MessageState::Input { origin, .. } = &mut initial.state {
            *origin = InputOrigin::Agent {
                source: source.reference(None),
            };
        }
        let mut branch = Branch::root(child.selected_branch_id, child.id);
        let mut execution = branch
            .claim(
                &mut initial,
                MessageId::new(),
                "2026-11-16T00:00:00Z".into(),
            )
            .unwrap();
        execution
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let record = SourceCreation {
            session_id: child.id,
            source_session: owner.id,
            source_part: None,
            input_id: Some(initial.id),
            request: fingerprint,
            source_operation: Some(operation.id),
        };
        let receipt = SourceReceipt::Input(SourceAgentReceipt {
            agent_id: child.id,
            message_id: initial.id,
        });
        let row = SourceOperation {
            owner_session: owner.id,
            operation_id: operation.id,
            request: operation,
            receipt,
        };
        let sessions = vec![owner, child];
        let messages = vec![source, initial, execution];
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        let operations =
            operation_migration::convert(vec![row], &sessions, &messages, &converted).unwrap();
        (sessions, messages, record, operations)
    }
    #[test]
    fn tool_creation_retains_missing_final_part_provenance_and_exact_historical_fingerprint() {
        let (sessions, messages, mut record) = tool();
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        let rows = convert(vec![record.clone()], &sessions, &messages, &converted, &[]).unwrap();
        assert_eq!(rows[0].request, record.request);
        assert_eq!(
            rows[0].input_id,
            ItemId::from(uuid::Uuid::from(record.input_id.unwrap()))
        );
        let Reference::Invocation { target: resolved } = converted
            .resolve(
                messages[2].origin().unwrap().source().unwrap(),
                &messages[1],
                true,
            )
            .unwrap()
        else {
            panic!("missing tool must retain invocation provenance");
        };
        assert_ne!(resolved.tool_item_id, rows[0].input_id);
        assert_eq!(
            rows[0].source,
            CreationSource::Tool {
                invocation: resolved.clone()
            }
        );
        assert!(converted
            .items
            .iter()
            .all(|item| item.id != resolved.tool_item_id));
        assert!(messages[1].parts.is_empty());
        assert_eq!(
            converted
                .items
                .iter()
                .filter(|item| item.session_id == sessions[0].id)
                .count(),
            1,
            "only the owner trigger, not an invented tool Item"
        );
        record.request = Value::Null;
        assert_eq!(
            convert(vec![record], &sessions, &messages, &converted, &[]).unwrap()[0].request,
            Value::Null
        );
        let encoded = serde_json::to_vec(&rows).unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<TargetCreation>>(&encoded).unwrap(),
            rows
        );
    }
    #[test]
    fn confirmed_spawn_tool_and_initial_input_keep_distinct_exact_target_identities() {
        let (sessions, mut messages, record) = tool();
        let part = record.source_part.unwrap();
        messages[1].parts.push(crate::legacy::Part {
            id: part,
            body: crate::legacy::PartBody::Tool {
                call_id: ash_core::ToolCallId::new(),
                name: "spawn_agent".into(),
                preview: Box::default(),
                progress: ash_core::ToolProgress::Finished {
                    input: serde_json::json!({"name":"child"}),
                    result: Ok("created".into()),
                },
            },
            provider: None,
        });
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        let rows = convert(vec![record.clone()], &sessions, &messages, &converted, &[]).unwrap();
        let Reference::Item {
            target: mapped_tool,
        } = &converted.part_references[&part]
        else {
            panic!("tool must map to an Item");
        };
        let Reference::Item {
            target: mapped_input,
        } = &converted.references[&record.input_id.unwrap()]
        else {
            panic!("input must map to an Item");
        };
        assert_ne!(mapped_tool.item_id, mapped_input.item_id);
        assert_eq!(
            mapped_input.item_id,
            ItemId::from(uuid::Uuid::from(record.input_id.unwrap()))
        );
        assert_eq!(rows[0].input_id, mapped_input.item_id);
        assert_eq!(
            rows[0].source,
            CreationSource::Tool {
                invocation: InvocationRef {
                    session_id: sessions[0].id,
                    turn_id: uuid::Uuid::from(messages[1].id).into(),
                    tool_item_id: mapped_tool.item_id,
                }
            }
        );
        let tool = converted
            .items
            .iter()
            .find(|item| item.id == mapped_tool.item_id)
            .unwrap();
        assert_eq!(tool.session_id, sessions[0].id);
        assert!(
            matches!(&tool.body, ash_core::ItemBody::Tool { name, .. } if name == "spawn_agent")
        );
        let input = converted
            .items
            .iter()
            .find(|item| item.id == mapped_input.item_id)
            .unwrap();
        assert_eq!(input.session_id, sessions[1].id);
        assert!(matches!(input.body, ash_core::ItemBody::Message { .. }));
        assert_eq!(converted.items.len(), 3);
        assert_eq!(rows[0].request, record.request);
    }
    #[test]
    fn host_creation_matches_its_ledger_after_initial_input_is_claimed_and_finished() {
        let (sessions, messages, record, operations) = host();
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        let rows = convert(
            vec![record.clone()],
            &sessions,
            &messages,
            &converted,
            &operations,
        )
        .unwrap();
        assert_eq!(rows[0].request, record.request);
        assert_eq!(
            rows[0].source,
            CreationSource::Host {
                operation_id: operations[0].operation_id,
                source: operations[0].request.source.clone()
            }
        );
        let initial = converted
            .items
            .iter()
            .find(|item| item.id == rows[0].input_id)
            .unwrap();
        assert_eq!(
            initial.turn_id,
            ash_core::TurnId::from(uuid::Uuid::from(messages[2].id))
        );
        assert!(converted
            .turns
            .iter()
            .all(|turn| turn.id
                != ash_core::TurnId::from(uuid::Uuid::from(record.input_id.unwrap()))));
        assert_eq!(
            convert(vec![record], &sessions, &messages, &converted, &operations).unwrap(),
            rows
        );
    }
    #[test]
    fn converts_a_legacy_tool_creation_with_a_steer_initial_input() {
        let (sessions, mut messages, mut record) = tool();
        let initial = messages
            .iter_mut()
            .find(|message| Some(message.id) == record.input_id)
            .unwrap();
        let crate::legacy::MessageState::Input { mode, .. } = &mut initial.state else {
            panic!("expected a creation input");
        };
        *mode = InputMode::Steer;
        initial.id = MessageId::new();
        record.input_id = Some(initial.id);
        record.request = serde_json::json!({"reply_mode": "none"});
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        let rows = convert(vec![record], &sessions, &messages, &converted, &[]).unwrap();
        assert!(converted.items.iter().any(|item| {
            item.id == rows[0].input_id
                && matches!(
                    &item.body,
                    ash_core::ItemBody::Message { submission: Some(submission), .. }
                        if submission.original_mode == InputMode::Steer
                )
        }));
    }
    #[test]
    fn rejects_wrong_owner_part_initial_input_ambiguous_source_and_duplicate_child() {
        let (sessions, messages, record) = tool();
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        for defect in 0..6 {
            let mut bad = record.clone();
            match defect {
                0 => bad.source_session = sessions[1].id,
                1 => bad.source_part = Some(PartId::new()),
                2 => bad.input_id = None,
                3 => bad.input_id = Some(messages[0].id),
                4 => bad.source_operation = Some(OperationId::new()),
                5 => bad.source_part = None,
                _ => unreachable!(),
            }
            assert!(convert(vec![bad], &sessions, &messages, &converted, &[]).is_err());
        }
        assert!(convert(
            vec![record.clone(), record],
            &sessions,
            &messages,
            &converted,
            &[]
        )
        .is_err());
    }
    #[test]
    fn rejects_host_ledger_and_fingerprint_mismatches_without_private_diagnostics() {
        let (sessions, messages, record, operations) = host();
        let converted = crate::turn_migration::convert(&messages, &[]).unwrap();
        for defect in 0..6 {
            let mut bad = record.clone();
            let mut ledger = operations.clone();
            match defect {
                0 => bad.source_operation = Some(OperationId::new()),
                1 => bad.request = serde_json::json!({"private":"PRIVATE_BAD_FINGERPRINT"}),
                2 => {
                    ledger[0].request.action = HostAction::Interrupt {
                        target: sessions[1].id,
                    }
                }
                3 => {
                    let OperationReceipt::Input(receipt) = &mut ledger[0].receipt else {
                        unreachable!()
                    };
                    receipt.input_item_id = uuid::Uuid::from(messages[0].id).into();
                }
                4 => ledger[0].request.source.item_id = uuid::Uuid::from(messages[1].id).into(),
                5 => ledger[0].request.id = OperationId::new(),
                _ => unreachable!(),
            }
            let error = convert(vec![bad], &sessions, &messages, &converted, &ledger)
                .unwrap_err()
                .to_string();
            assert!(!error.contains("PRIVATE_BAD_FINGERPRINT"));
            assert!(!error.contains("original task"));
        }
    }
}
