//! Typed conversion of the acceptance ledger; never replay or authorize an operation.
use crate::legacy::{InputOrigin, Message, MessageRef};
use crate::{
    operations::{
        AgentReceipt, AgentTask, CreateAgent, DeliveryMode, HostAction, HostOperation, OperationId,
        OperationReceipt,
    },
    turn_migration::Converted,
    Session,
};
use ash_core::{
    AshError, Input, InputMode, ItemId, ItemRef, MessageId, Reference, SessionId, TurnRef,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, AshError>;

/// An offline ledger row, not an executable operation or a permanent identity alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OperationRecord<S, I, R> {
    pub owner_session: SessionId,
    pub operation_id: OperationId,
    pub request: HostOperation<S, I>,
    pub receipt: R,
}
pub(crate) type SourceOperation = OperationRecord<MessageRef, MessageId, SourceReceipt>;
pub(crate) type TargetOperation =
    OperationRecord<ItemRef, ItemId, OperationReceipt<ItemId, TurnRef>>;

/// Exact schema27 receipt JSON; the historical `message_id` key is not the target key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SourceAgentReceipt {
    pub agent_id: SessionId,
    pub message_id: MessageId,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum SourceReceipt {
    Input(SourceAgentReceipt),
    Interrupted {
        target: SessionId,
        execution: Option<MessageId>,
    },
}

pub(crate) fn source_identity(
    operation: &HostOperation<MessageRef, MessageId>,
    kind: &str,
) -> uuid::Uuid {
    uuid::Uuid::new_v5(
        &operation.id.0,
        format!("ash.host.{kind}/{}", operation.source.session_id).as_bytes(),
    )
}

fn invalid(owner: SessionId, reason: &str) -> AshError {
    AshError::Config(format!("Operation migration: {owner}: {reason}").into())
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
            .ok_or_else(|| invalid(id, "missing historical session; conversion is unsupported"))
    }
    fn message(&self, id: MessageId) -> Result<&Message> {
        self.messages.get(&id).copied().ok_or_else(|| AshError::Config(format!("Operation migration: {id}: missing historical message; conversion is unsupported").into()))
    }
    fn input(&self, reference: &MessageRef) -> Result<ItemRef> {
        let message = self.message(reference.message_id)?;
        if reference.part_id.is_some()
            || message.session_id != reference.session_id
            || message.delivery().is_none()
        {
            return Err(invalid(
                reference.session_id,
                "expected a whole, accepted input reference",
            ));
        }
        let Reference::Item { target } = self.converted.resolve(reference, message, false)? else {
            return Err(invalid(
                reference.session_id,
                "input did not map to an Item",
            ));
        };
        if target.content_index.is_some() {
            return Err(invalid(
                reference.session_id,
                "input reference was narrowed to Content",
            ));
        }
        Ok(target)
    }
    fn channel_request(&self, owner: SessionId, id: Option<MessageId>) -> Result<Option<ItemId>> {
        id.map(|id| {
            let message = self.message(id)?;
            if message.session_id != owner
                || !matches!(message.origin(), Some(InputOrigin::Channel { .. }))
            {
                return Err(invalid(
                    owner,
                    "request_id is not the owner's original channel input",
                ));
            }
            Ok(self.input(&message.reference(None))?.item_id)
        })
        .transpose()
    }
    fn input_receipt(
        &self,
        operation: &HostOperation<MessageRef, MessageId>,
        receipt: SourceAgentReceipt,
        target: &Session,
        input: &Input,
        mode: InputMode,
    ) -> Result<AgentReceipt<ItemId>> {
        let expected = MessageId::from(source_identity(operation, "input"));
        let message = self.message(receipt.message_id)?;
        if receipt.agent_id != target.id
            || receipt.message_id != expected
            || message.session_id != target.id
            || message.input_mode() != Some(mode)
            || !matches!(message.origin(), Some(InputOrigin::Agent { source }) if source == &operation.source)
            || message.input_content() != *input
        {
            return Err(invalid(
                operation.source.session_id,
                "receipt does not match the accepted input and original action",
            ));
        }
        Ok(AgentReceipt {
            agent_id: target.id,
            input_item_id: self.input(&message.reference(None))?.item_id,
        })
    }
    fn child(&self, owner: &Session, id: SessionId) -> Result<&Session> {
        let child = self.session(id)?;
        if owner.parent_id.is_some()
            || owner.root_id != owner.id
            || child.parent_id != Some(owner.id)
            || child.root_id != owner.id
        {
            return Err(invalid(
                owner.id,
                "operation target is not a direct child of its root owner",
            ));
        }
        Ok(child)
    }
    fn create_receipt(
        &self,
        owner: &Session,
        operation: &HostOperation<MessageRef, MessageId>,
        receipt: SourceAgentReceipt,
        request: &CreateAgent<MessageId>,
    ) -> Result<AgentReceipt<ItemId>> {
        if receipt.agent_id != SessionId::from(source_identity(operation, "child")) {
            return Err(invalid(
                owner.id,
                "created child identity does not match the operation",
            ));
        }
        self.input_receipt(
            operation,
            receipt.clone(),
            self.child(owner, receipt.agent_id)?,
            &request.input,
            InputMode::Followup,
        )
    }
    fn create_request(
        &self,
        owner: SessionId,
        request: CreateAgent<MessageId>,
    ) -> Result<CreateAgent<ItemId>> {
        Ok(CreateAgent {
            name: request.name,
            input: request.input,
            profile: request.profile,
            request_id: self.channel_request(owner, request.request_id)?,
        })
    }
    fn convert(&self, record: SourceOperation) -> Result<TargetOperation> {
        let owner = self.session(record.owner_session)?;
        let operation = &record.request;
        if record.operation_id != operation.id || operation.source.session_id != owner.id {
            return Err(invalid(
                owner.id,
                "ledger owner or operation identity mismatch",
            ));
        }
        let source = self.input(&operation.source)?;
        // Keep the original request intact while proving its receipt. Only the
        // typed identifiers change; names, Inputs, profiles and workspace stay exact.
        let receipt = match (&operation.action, record.receipt) {
            (
                HostAction::Create(request) | HostAction::CreateInWorkspace { request, .. },
                SourceReceipt::Input(receipt),
            ) => OperationReceipt::Input(self.create_receipt(owner, operation, receipt, request)?),
            (HostAction::Deliver { target, task, mode }, SourceReceipt::Input(receipt)) => {
                let target = self.session(*target)?;
                if target.parent_id != Some(owner.id) && owner.parent_id != Some(target.id) {
                    return Err(invalid(
                        owner.id,
                        "delivery target is outside the parent/direct-child relationship",
                    ));
                }
                match mode {
                    DeliveryMode::Followup => {
                        self.child(owner, target.id)?;
                    }
                    DeliveryMode::Inject if task.request_id.is_some() => {
                        return Err(invalid(owner.id, "Inject cannot bind a channel request"))
                    }
                    DeliveryMode::Inject => {}
                }
                OperationReceipt::Input(self.input_receipt(
                    operation,
                    receipt,
                    target,
                    &task.input,
                    (*mode).into(),
                )?)
            }
            (
                HostAction::Interrupt { target },
                SourceReceipt::Interrupted {
                    target: actual,
                    execution,
                },
            ) => {
                if *target != actual {
                    return Err(invalid(owner.id, "interruption receipt target mismatch"));
                }
                self.child(owner, actual)?;
                let execution = execution
                    .map(|id| {
                        let message = self.message(id)?;
                        if message.session_id != actual {
                            return Err(invalid(
                                owner.id,
                                "interrupted execution belongs to another target",
                            ));
                        }
                        let Reference::Turn { target } =
                            self.converted
                                .resolve(&message.reference(None), message, false)?
                        else {
                            return Err(invalid(
                                owner.id,
                                "interruption receipt does not identify a real execution",
                            ));
                        };
                        Ok(target)
                    })
                    .transpose()?;
                OperationReceipt::Interrupted {
                    target: actual,
                    execution,
                }
            }
            _ => {
                return Err(invalid(
                    owner.id,
                    "action and receipt variants do not match",
                ))
            }
        };
        let action = match record.request.action {
            HostAction::Create(request) => {
                HostAction::Create(self.create_request(owner.id, request)?)
            }
            HostAction::CreateInWorkspace { request, workspace } => HostAction::CreateInWorkspace {
                request: self.create_request(owner.id, request)?,
                workspace,
            },
            HostAction::Deliver { target, task, mode } => HostAction::Deliver {
                target,
                task: AgentTask {
                    input: task.input,
                    request_id: self.channel_request(owner.id, task.request_id)?,
                },
                mode,
            },
            HostAction::Interrupt { target } => HostAction::Interrupt { target },
        };
        Ok(TargetOperation {
            owner_session: owner.id,
            operation_id: record.operation_id,
            request: HostOperation {
                id: record.operation_id,
                source,
                action,
            },
            receipt,
        })
    }
}

pub(crate) fn convert(
    records: Vec<SourceOperation>,
    sessions: &[Session],
    messages: &[Message],
    converted: &Converted,
) -> Result<Vec<TargetOperation>> {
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
            "Operation migration: duplicate source identity".into(),
        ));
    }
    let mut identities = HashSet::new();
    records
        .into_iter()
        .map(|record| {
            if !identities.insert((record.owner_session, record.operation_id.0)) {
                return Err(invalid(
                    record.owner_session,
                    "duplicate operation identity",
                ));
            }
            facts.convert(record)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::MessageResult;
    use crate::legacy::{Branch, MessageExecution, MessageState, PartRef};
    use crate::legacy::{Part, PartBody};
    use crate::operations::AgentProfile;
    use ash_core::{BranchId, Content, ProjectId, QueueOrder, TurnId, Usage};

    fn session(parent: Option<&Session>, id: SessionId) -> Session {
        Session {
            id,
            parent_id: parent.map(|parent| parent.id),
            root_id: parent.map_or(id, |parent| parent.root_id),
            project_id: parent.map_or_else(ProjectId::new, |parent| parent.project_id),
            selected_branch_id: BranchId::new(),
            name: "current name may differ from the original operation".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture"), None, None),
            archived: false,
            revision: 1,
            origin: None,
            created_at: "2026-11-16T00:00:00Z".into(),
            updated_at: "2026-11-16T00:00:00Z".into(),
        }
    }
    fn input(session: &Session, id: MessageId, content: Input, order: u64) -> Message {
        Message::input(
            id,
            session.id,
            session.selected_branch_id,
            content,
            QueueOrder(order),
            "2026-11-16T00:00:00Z".into(),
        )
    }
    fn agent_input(
        target: &Session,
        operation: &HostOperation<MessageRef, MessageId>,
        body: Input,
        mode: InputMode,
    ) -> Message {
        let mut message = input(
            target,
            MessageId::from(source_identity(operation, "input")),
            body,
            2,
        );
        if let MessageState::Input {
            mode: actual,
            origin,
            ..
        } = &mut message.state
        {
            *actual = mode;
            *origin = InputOrigin::Agent {
                source: operation.source.clone(),
            };
        }
        message
    }
    fn facts(messages: &[Message]) -> Converted {
        crate::turn_migration::convert(messages, &[]).unwrap()
    }
    fn delivery() -> (Session, Session, Message, Message, SourceOperation) {
        let owner = session(None, SessionId::new());
        let child = session(Some(&owner), SessionId::new());
        let source = input(&owner, MessageId::new(), "accepted owner input".into(), 1);
        let request = HostOperation {
            id: OperationId::new(),
            source: source.reference(None),
            action: HostAction::Deliver {
                target: child.id,
                task: AgentTask {
                    input: "original task".into(),
                    request_id: None,
                },
                mode: DeliveryMode::Inject,
            },
        };
        let task = agent_input(&child, &request, "original task".into(), InputMode::Inject);
        let record = SourceOperation {
            owner_session: owner.id,
            operation_id: request.id,
            receipt: SourceReceipt::Input(SourceAgentReceipt {
                agent_id: child.id,
                message_id: task.id,
            }),
            request,
        };
        (owner, child, source, task, record)
    }
    #[test]
    fn preserves_original_workspace_request_content_and_pending_or_withdrawn_source_identity() {
        for withdrawn in [false, true] {
            let owner = session(None, SessionId::new());
            let mut source = input(&owner, MessageId::new(), "accepted source".into(), 1);
            if withdrawn {
                source.withdraw("2026-11-16T00:00:01Z".into()).unwrap();
            }
            let mut channel = input(
                &owner,
                MessageId::new(),
                "original channel request".into(),
                2,
            );
            if let MessageState::Input { origin, .. } = &mut channel.state {
                *origin = InputOrigin::Channel {
                    channel_id: "fixture-channel".into(),
                    sender: "sender".into(),
                };
            }
            let payload = Input {
                content: vec![
                    Content::Text("original task text".into()),
                    Content::Image {
                        media_type: "image/png".into(),
                        data: vec![1, 2, 3].into(),
                    },
                ],
            };
            let workspace = ProjectId::new();
            let request = HostOperation {
                id: OperationId::new(),
                source: source.reference(None),
                action: HostAction::CreateInWorkspace {
                    request: CreateAgent {
                        name: " original name ".into(),
                        input: payload.clone(),
                        profile: Some(AgentProfile::Review),
                        request_id: Some(channel.id),
                    },
                    workspace,
                },
            };
            let child = session(
                Some(&owner),
                SessionId::from(source_identity(&request, "child")),
            );
            let task = agent_input(&child, &request, payload.clone(), InputMode::Followup);
            let record = SourceOperation {
                owner_session: owner.id,
                operation_id: request.id,
                request,
                receipt: SourceReceipt::Input(SourceAgentReceipt {
                    agent_id: child.id,
                    message_id: task.id,
                }),
            };
            let messages = vec![source.clone(), channel.clone(), task.clone()];
            let converted = facts(&messages);
            let rows = convert(
                vec![record.clone()],
                &[owner.clone(), child.clone()],
                &messages,
                &converted,
            )
            .unwrap();
            assert_eq!(rows[0].owner_session, owner.id);
            assert_eq!(rows[0].operation_id, record.operation_id);
            assert_eq!(
                rows[0].request.source,
                ItemRef {
                    session_id: owner.id,
                    item_id: uuid::Uuid::from(source.id).into(),
                    content_index: None
                }
            );
            assert!(
                matches!(&rows[0].request.action, HostAction::CreateInWorkspace { request, workspace: actual }
                if *actual == workspace && request.name == " original name " && request.input == payload && request.profile == Some(AgentProfile::Review) && request.request_id == Some(ItemId::from(uuid::Uuid::from(channel.id))))
            );
            assert!(
                matches!(&rows[0].receipt, OperationReceipt::Input(receipt) if receipt.agent_id == child.id && receipt.input_item_id == ItemId::from(uuid::Uuid::from(task.id)))
            );
            let encoded = serde_json::to_vec(&rows).unwrap();
            assert_eq!(
                serde_json::from_slice::<Vec<TargetOperation>>(&encoded).unwrap(),
                rows
            );
            let mut bad = record;
            let HostAction::CreateInWorkspace { request, .. } = &mut bad.request.action else {
                unreachable!()
            };
            request.request_id = Some(source.id);
            assert!(convert(vec![bad], &[owner, child], &messages, &converted).is_err());
        }
    }
    #[test]
    fn consumed_receipt_keeps_the_item_identity_when_the_pending_owner_disappears() {
        let (owner, child, source, mut task, mut record) = delivery();
        let HostAction::Deliver { mode, .. } = &mut record.request.action else {
            unreachable!()
        };
        *mode = DeliveryMode::Followup;
        if let MessageState::Input { mode, .. } = &mut task.state {
            *mode = InputMode::Followup;
        }
        let mut branch = Branch::root(child.selected_branch_id, child.id);
        let mut trigger = input(&child, MessageId::new(), "earlier trigger".into(), 1);
        let mut execution = branch
            .claim(
                &mut trigger,
                MessageId::new(),
                "2026-11-16T00:00:00Z".into(),
            )
            .unwrap();
        let receipt = Part::new(PartBody::Received {
            input_ids: vec![task.id],
        });
        task.consume(PartRef {
            session_id: child.id,
            message_id: execution.id,
            part_id: receipt.id,
        })
        .unwrap();
        execution.parts = vec![receipt];
        execution
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let messages = vec![source, trigger, execution.clone(), task.clone()];
        let converted = facts(&messages);
        let rows = convert(
            vec![record.clone()],
            &[owner.clone(), child.clone()],
            &messages,
            &converted,
        )
        .unwrap();
        assert!(
            matches!(&rows[0].receipt, OperationReceipt::Input(receipt) if receipt.input_item_id == ItemId::from(uuid::Uuid::from(task.id)))
        );
        assert_eq!(
            converted
                .items
                .iter()
                .find(|item| item.id == ItemId::from(uuid::Uuid::from(task.id)))
                .unwrap()
                .turn_id,
            TurnId::from(uuid::Uuid::from(execution.id))
        );
        assert!(converted
            .turns
            .iter()
            .all(|turn| turn.id != TurnId::from(uuid::Uuid::from(task.id))));
        assert_eq!(
            convert(vec![record], &[owner, child], &messages, &converted).unwrap(),
            rows
        );
    }
    #[test]
    fn interruption_keeps_none_or_the_exact_real_execution_reference() {
        let (owner, child, source, _, _) = delivery();
        let mut branch = Branch::root(child.selected_branch_id, child.id);
        let mut trigger = input(&child, MessageId::new(), "trigger".into(), 1);
        let mut execution = branch
            .claim(
                &mut trigger,
                MessageId::new(),
                "2026-11-16T00:00:00Z".into(),
            )
            .unwrap();
        execution
            .finish(
                MessageResult::Interrupted,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let messages = vec![source.clone(), trigger, execution.clone()];
        let converted = facts(&messages);
        for interrupted in [None, Some(execution.id)] {
            let request = HostOperation {
                id: OperationId::new(),
                source: source.reference(None),
                action: HostAction::Interrupt { target: child.id },
            };
            let record = SourceOperation {
                owner_session: owner.id,
                operation_id: request.id,
                request,
                receipt: SourceReceipt::Interrupted {
                    target: child.id,
                    execution: interrupted,
                },
            };
            let rows = convert(
                vec![record],
                &[owner.clone(), child.clone()],
                &messages,
                &converted,
            )
            .unwrap();
            assert_eq!(
                rows[0].receipt,
                OperationReceipt::Interrupted {
                    target: child.id,
                    execution: interrupted.map(|id| TurnRef {
                        session_id: child.id,
                        turn_id: uuid::Uuid::from(id).into()
                    })
                }
            );
        }
    }
    #[test]
    fn source_receipt_roundtrips_the_historical_message_id_key() {
        let source = SourceReceipt::Input(SourceAgentReceipt {
            agent_id: SessionId::new(),
            message_id: MessageId::new(),
        });
        let json = serde_json::to_value(&source).unwrap();
        assert!(json.get("message_id").is_some());
        assert!(json.get("input_item_id").is_none());
        assert_eq!(
            serde_json::from_value::<SourceReceipt>(json).unwrap(),
            source
        );
    }

    #[test]
    fn rejects_owner_source_receipt_spec_and_variant_tampering_without_private_diagnostics() {
        let (owner, child, source, task, record) = delivery();
        let messages = vec![source.clone(), task.clone()];
        let converted = facts(&messages);
        for defect in 0..9 {
            let mut bad = record.clone();
            match defect {
                0 => bad.owner_session = child.id,
                1 => bad.operation_id = OperationId::new(),
                2 => bad.request.source.part_id = Some(source.parts[0].id),
                3 => bad.request.source.message_id = task.id,
                4 => {
                    let SourceReceipt::Input(receipt) = &mut bad.receipt else {
                        unreachable!()
                    };
                    receipt.agent_id = owner.id;
                }
                5 => {
                    let SourceReceipt::Input(receipt) = &mut bad.receipt else {
                        unreachable!()
                    };
                    receipt.message_id = source.id;
                }
                6 => {
                    let HostAction::Deliver { task, .. } = &mut bad.request.action else {
                        unreachable!()
                    };
                    task.input = "PRIVATE_TAMPERED_SPEC".into();
                }
                7 => {
                    let HostAction::Deliver { task, .. } = &mut bad.request.action else {
                        unreachable!()
                    };
                    task.request_id = Some(source.id);
                }
                8 => bad.request.action = HostAction::Interrupt { target: child.id },
                _ => unreachable!(),
            }
            let error = convert(
                vec![bad],
                &[owner.clone(), child.clone()],
                &messages,
                &converted,
            )
            .unwrap_err()
            .to_string();
            assert!(!error.contains("PRIVATE_TAMPERED_SPEC"));
            assert!(!error.contains("original task"));
        }
        let mut changed = task.clone();
        if let MessageState::Input { origin, .. } = &mut changed.state {
            *origin = InputOrigin::Agent {
                source: source.reference(Some(source.parts[0].id)),
            };
        }
        let changed_messages = vec![source, changed];
        assert!(convert(
            vec![record.clone()],
            &[owner.clone(), child.clone()],
            &changed_messages,
            &facts(&changed_messages)
        )
        .is_err());
        assert!(convert(vec![record], &[owner], &messages, &converted)
            .unwrap_err()
            .to_string()
            .contains("unsupported"));
    }
    #[test]
    fn rejects_input_preserved_and_missing_execution_ids_in_interruption_receipts() {
        let (owner, child, source, _, _) = delivery();
        let mut branch = Branch::root(child.selected_branch_id, child.id);
        let mut trigger = input(&child, MessageId::new(), "trigger".into(), 1);
        let mut execution = branch
            .claim(
                &mut trigger,
                MessageId::new(),
                "2026-11-16T00:00:00Z".into(),
            )
            .unwrap();
        execution.parts = vec![Part::text("original output")];
        execution
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let mut prefix = execution.clone();
        prefix.id = MessageId::new();
        prefix.parts = vec![Part::text("original output")];
        prefix.state = MessageState::Assistant {
            execution: MessageExecution::Finished {
                started_at: "2026-11-16T00:00:02Z".into(),
                finished_at: "2026-11-16T00:00:02Z".into(),
                result: MessageResult::Preserved,
                usage: Usage::default(),
            },
        };
        let messages = vec![source.clone(), trigger.clone(), execution, prefix.clone()];
        let converted = facts(&messages);
        for invalid_execution in [trigger.id, prefix.id, MessageId::new()] {
            let request = HostOperation {
                id: OperationId::new(),
                source: source.reference(None),
                action: HostAction::Interrupt { target: child.id },
            };
            let record = SourceOperation {
                owner_session: owner.id,
                operation_id: request.id,
                request,
                receipt: SourceReceipt::Interrupted {
                    target: child.id,
                    execution: Some(invalid_execution),
                },
            };
            assert!(convert(
                vec![record],
                &[owner.clone(), child.clone()],
                &messages,
                &converted
            )
            .is_err());
        }
    }
}
