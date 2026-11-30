//! Pure, offline schema-27 fact conversion. This module never writes a database.
use crate::legacy::MessageResult;
use crate::legacy::{
    Branch, Delivery, InputOrigin, Message, MessageExecution, MessageRef, MessageState,
};
use crate::legacy::{Part, PartBody, SummaryProgress};
use ash_core::{
    AshError, BranchId, Item, ItemBody, ItemId, ItemRef, ItemSummary, MessageContent, MessageId,
    MessageSource, PartId, Reference, SessionId, Submission, Turn, TurnCursor, TurnId, TurnKind,
    TurnRef, TurnResult, TurnState,
};
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, AshError>;

pub(crate) struct Converted {
    pub turns: Vec<Turn>,
    pub items: Vec<Item>,
    pub branches: Vec<ConvertedBranch>,
    pub references: HashMap<MessageId, Reference>,
    pub part_references: HashMap<PartId, Reference>,
    part_item_ids: PartIds,
    /// A claim alone cannot prove initial model-input consumption.
    pub unproven_initial_consumption: usize,
}
pub(crate) struct ConvertedBranch {
    pub id: BranchId,
    pub session_id: SessionId,
    pub head: Option<ConvertedHead>,
    pub fork: Option<TurnCursor>,
}
pub(crate) enum ConvertedHead {
    Running { turn_id: TurnId },
    Fixed { cursor: TurnCursor },
}

fn turn_id(id: MessageId) -> TurnId {
    uuid::Uuid::from(id).into()
}
fn input_id(id: MessageId) -> ItemId {
    uuid::Uuid::from(id).into()
}
fn part_id(id: PartId) -> ItemId {
    uuid::Uuid::from(id).into()
}
fn invalid(id: MessageId, reason: &str) -> AshError {
    AshError::Config(format!("Turn migration: {id}: {reason}").into())
}
fn item_reference(session: SessionId, item: ItemId, content_index: Option<u64>) -> Reference {
    Reference::Item {
        target: ItemRef {
            session_id: session,
            item_id: item,
            content_index,
        },
    }
}
fn result(result: &MessageResult) -> Result<TurnResult> {
    Ok(match result {
        MessageResult::Yielded => TurnResult::Yielded,
        MessageResult::Stopped(reason) => TurnResult::Stopped(reason.clone()),
        MessageResult::Cancelled => TurnResult::Cancelled,
        MessageResult::Interrupted => TurnResult::Interrupted,
        MessageResult::Truncated => TurnResult::Truncated,
        MessageResult::Failed(error) => TurnResult::Failed(error.clone()),
        MessageResult::Preserved => {
            return Err(AshError::Config(
                "Turn migration: preserved history is not an execution result".into(),
            ))
        }
    })
}
impl Converted {
    pub(crate) fn tool_item_id(&self, part: PartId) -> Result<ItemId> {
        mapped_part_id(part, &self.part_item_ids)
    }
    /// Resolve against the canonical legacy message, checking Part ownership before
    /// consulting the temporary migration maps. Provenance is not evidence.
    pub(crate) fn resolve(
        &self,
        reference: &MessageRef,
        message: &Message,
        provenance: bool,
    ) -> Result<Reference> {
        resolve_reference(
            reference,
            message,
            &self.references,
            &self.part_references,
            &self.part_item_ids,
            provenance,
        )
    }
}

#[derive(Default)]
struct PartIds {
    inputs: HashSet<ItemId>,
    by_part: HashMap<PartId, ItemId>,
    owners: HashMap<ItemId, PartId>,
}
impl PartIds {
    fn get(&self, part: &PartId) -> Option<&ItemId> {
        self.by_part.get(part)
    }
    fn insert(&mut self, part: PartId, item: ItemId) {
        self.by_part.insert(part, item);
        self.owners.insert(item, part);
    }
}

fn mapped_part_id(id: PartId, identities: &PartIds) -> Result<ItemId> {
    let collision = identities.inputs.contains(&part_id(id));
    let target = if collision {
        uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            format!("ash.turn_item.part/{id}").as_bytes(),
        )
        .into()
    } else {
        part_id(id)
    };
    if identities
        .owners
        .get(&target)
        .is_some_and(|source| *source != id)
        || identities.inputs.contains(&target)
    {
        return Err(AshError::Config(
            "migration part identity collides with another canonical identity".into(),
        ));
    }
    Ok(target)
}

fn resolve_reference(
    reference: &MessageRef,
    message: &Message,
    references: &HashMap<MessageId, Reference>,
    parts: &HashMap<PartId, Reference>,
    identities: &PartIds,
    provenance: bool,
) -> Result<Reference> {
    if message.id != reference.message_id || message.session_id != reference.session_id {
        return Err(invalid(
            reference.message_id,
            "reference message/session mismatch",
        ));
    }
    if let Some(id) = reference.part_id {
        if message.parts.iter().any(|part| part.id == id) {
            return parts
                .get(&id)
                .cloned()
                .ok_or_else(|| invalid(message.id, "unresolved part reference"));
        }
        if parts.contains_key(&id) {
            return Err(invalid(
                message.id,
                "part belongs to a different legacy message",
            ));
        }
        if provenance && matches!(references.get(&message.id), Some(Reference::Turn { .. })) {
            return Ok(Reference::Invocation {
                target: ash_core::InvocationRef {
                    session_id: message.session_id,
                    turn_id: turn_id(message.id),
                    tool_item_id: mapped_part_id(id, identities)?,
                },
            });
        }
        return Err(invalid(message.id, "missing confirmed part"));
    }
    references
        .get(&message.id)
        .cloned()
        .ok_or_else(|| invalid(message.id, "unresolved message reference"))
}

struct Index<'a> {
    messages: HashMap<MessageId, &'a Message>,
    sessions: HashSet<SessionId>,
    references: HashMap<MessageId, Reference>,
    parts: HashMap<PartId, Reference>,
    owners: HashMap<ItemId, TurnId>,
    part_item_ids: PartIds,
}
impl<'a> Index<'a> {
    fn message(&self, id: MessageId) -> Result<&'a Message> {
        self.messages
            .get(&id)
            .copied()
            .ok_or_else(|| invalid(id, "missing referenced message"))
    }
    fn resolve(&self, reference: &MessageRef, provenance: bool) -> Result<Reference> {
        resolve_reference(
            reference,
            self.message(reference.message_id)?,
            &self.references,
            &self.parts,
            &self.part_item_ids,
            provenance,
        )
    }
    fn agent_source(&self, source: &MessageRef) -> Result<Reference> {
        // A surviving input can retain the invocation of a deleted sender.
        if let Some(part) = source.part_id.filter(|part| {
            !self.sessions.contains(&source.session_id)
                && !self.messages.contains_key(&source.message_id)
                && !self.parts.contains_key(part)
        }) {
            return Ok(Reference::Invocation {
                target: ash_core::InvocationRef {
                    session_id: source.session_id,
                    turn_id: turn_id(source.message_id),
                    tool_item_id: mapped_part_id(part, &self.part_item_ids)?,
                },
            });
        }
        self.resolve(source, true)
    }
    fn cursor(&self, message: MessageId, part: Option<PartId>) -> Result<TurnCursor> {
        let source = self.message(message)?;
        let reference = self.resolve(&source.reference(part), false)?;
        match reference {
            Reference::Turn { target } if !source.is_running() => Ok(TurnCursor::EndOfTurn {
                turn_id: target.turn_id,
            }),
            Reference::Slice { cursor, .. } => Ok(cursor),
            Reference::Item { target } => {
                let owner = self.owner_of_item(target.item_id)?;
                Ok(TurnCursor::ThroughItem {
                    turn_id: owner,
                    item_id: target.item_id,
                })
            }
            Reference::Selection { items, .. } => {
                let item = items
                    .last()
                    .copied()
                    .ok_or_else(|| invalid(message, "empty receipt selection"))?;
                Ok(TurnCursor::ThroughItem {
                    turn_id: self.owner_of_item(item)?,
                    item_id: item,
                })
            }
            _ => Err(invalid(
                message,
                "reference is not a fixed history boundary",
            )),
        }
    }
    fn owner_of_item(&self, item: ItemId) -> Result<TurnId> {
        self.owners
            .get(&item)
            .copied()
            .ok_or_else(|| AshError::Config("Turn migration: unresolved item owner".into()))
    }
    fn insert_owner(&mut self, message: MessageId, item: ItemId, owner: TurnId) -> Result<()> {
        if self.owners.insert(item, owner).is_some() {
            return Err(invalid(message, "colliding target item identities"));
        }
        Ok(())
    }
    fn summary_cursor(
        &self,
        message: &Message,
        summary: PartId,
        covered: MessageId,
        covered_part: Option<PartId>,
    ) -> Result<TurnCursor> {
        if let Some(part) = covered_part {
            let summary_position = message.parts.iter().position(|part| part.id == summary);
            let covered_position = message
                .parts
                .iter()
                .position(|candidate| candidate.id == part);
            if covered != message.id
                || !matches!((covered_position, summary_position), (Some(before), Some(after)) if before < after)
            {
                return Err(invalid(
                    message.id,
                    "summary must cover an earlier part of its own execution",
                ));
            }
        } else {
            let mut current = message.parent_id;
            let mut visited = HashSet::from([message.id]);
            let mut found = false;
            while let Some(id) = current {
                if !visited.insert(id) {
                    return Err(invalid(message.id, "cyclic summary ancestry"));
                }
                let ancestor = self.message(id)?;
                if ancestor.session_id != message.session_id {
                    return Err(invalid(message.id, "summary ancestor session mismatch"));
                }
                if id == covered {
                    found = true;
                    break;
                }
                current = ancestor.parent_id;
            }
            if !found {
                return Err(invalid(
                    message.id,
                    "summary coverage is not on its parent path",
                ));
            }
        }
        self.cursor(covered, covered_part)
    }
    fn input_owner(&self, message: &Message) -> Result<TurnId> {
        let owner = match message.delivery() {
            Some(Delivery::Queued | Delivery::Withdrawn { .. }) => return Ok(turn_id(message.id)),
            Some(Delivery::Claimed { by }) => *by,
            Some(Delivery::Consumed { by }) if by.session_id == message.session_id => by.message_id,
            _ => return Err(invalid(message.id, "invalid input ownership")),
        };
        let execution = self.message(owner)?;
        if execution.session_id != message.session_id
            || execution.branch_id != message.branch_id
            || !matches!(self.references.get(&owner), Some(Reference::Turn { .. }))
        {
            return Err(invalid(
                message.id,
                "input does not belong to a real execution",
            ));
        }
        Ok(turn_id(owner))
    }
    fn source(&self, origin: &InputOrigin) -> Result<MessageSource> {
        Ok(match origin {
            InputOrigin::User => MessageSource::User,
            InputOrigin::Goal { revision } => MessageSource::Goal {
                revision: *revision,
            },
            InputOrigin::Channel { channel_id, sender } => MessageSource::Channel {
                channel_id: channel_id.clone(),
                sender: sender.clone(),
            },
            InputOrigin::Agent { source } => MessageSource::Agent {
                source: self.agent_source(source)?,
            },
            InputOrigin::RequestCancelled { request } => MessageSource::RequestCancelled {
                request: self.resolve(request, true)?,
            },
            InputOrigin::AgentFinished {
                execution,
                result: outcome,
            } => {
                let Reference::Turn { target } = self.resolve(execution, false)? else {
                    return Err(invalid(
                        execution.message_id,
                        "completion source is not a real turn",
                    ));
                };
                MessageSource::AgentFinished {
                    execution: target,
                    result: result(outcome)?,
                }
            }
        })
    }
}

pub(crate) fn convert(
    messages: impl AsRef<[Message]>,
    branches: impl AsRef<[Branch]>,
) -> Result<Converted> {
    let messages = messages.as_ref();
    let branches = branches.as_ref();
    let mut index = Index {
        messages: HashMap::new(),
        sessions: branches
            .iter()
            .map(|branch| branch.session_id)
            .chain(messages.iter().map(|message| message.session_id))
            .collect(),
        references: HashMap::new(),
        parts: HashMap::new(),
        owners: HashMap::new(),
        part_item_ids: PartIds::default(),
    };
    let mut part_ids = HashSet::new();
    for message in messages {
        message
            .validate()
            .map_err(|_| invalid(message.id, "invalid legacy message"))?;
        if index.messages.insert(message.id, message).is_some()
            || message.parts.iter().any(|part| !part_ids.insert(part.id))
        {
            return Err(invalid(message.id, "duplicate legacy identity"));
        }
        if matches!(message.state, MessageState::Input { .. }) {
            index.references.insert(
                message.id,
                item_reference(message.session_id, input_id(message.id), None),
            );
        } else if message.result() != Some(&MessageResult::Preserved) {
            index.references.insert(
                message.id,
                Reference::Turn {
                    target: TurnRef {
                        session_id: message.session_id,
                        turn_id: turn_id(message.id),
                    },
                },
            );
        }
    }
    index.part_item_ids.inputs = index
        .references
        .values()
        .filter_map(|reference| match reference {
            Reference::Item { target } => Some(target.item_id),
            _ => None,
        })
        .collect();
    let required: HashSet<_> = messages
        .iter()
        .flat_map(|message| {
            let parts = message
                .parts
                .iter()
                .filter(|_| {
                    message.delivery().is_none()
                        && message.result() != Some(&MessageResult::Preserved)
                })
                .map(|part| part.id);
            let source = message
                .origin()
                .and_then(InputOrigin::source)
                .and_then(|source| source.part_id);
            parts.chain(source).chain(
                message
                    .reply_to
                    .as_ref()
                    .and_then(|reference| reference.part_id),
            )
        })
        .collect();
    for id in required {
        let target = mapped_part_id(id, &index.part_item_ids)?;
        index.part_item_ids.insert(id, target);
    }
    for message in messages {
        if matches!(message.state, MessageState::Input { .. }) {
            let owner = index.input_owner(message)?;
            index.insert_owner(message.id, input_id(message.id), owner)?;
            for (position, part) in message.parts.iter().enumerate() {
                index.parts.insert(
                    part.id,
                    item_reference(
                        message.session_id,
                        input_id(message.id),
                        Some(position as u64),
                    ),
                );
            }
        } else if message.result() != Some(&MessageResult::Preserved) {
            for part in &message.parts {
                let reference = match &part.body {
                    PartBody::Received { input_ids } => {
                        if input_ids.is_empty() || part.provider.is_some() {
                            return Err(invalid(message.id, "invalid receipt"));
                        }
                        let mut unique = HashSet::new();
                        for input in input_ids {
                            let input = index.message(*input)?;
                            if !unique.insert(input.id)
                                || input.session_id != message.session_id
                                || input.branch_id != message.branch_id
                                || !matches!(input.delivery(), Some(Delivery::Consumed { by }) if by.message_id == message.id && by.part_id == part.id && by.session_id == message.session_id)
                            {
                                return Err(invalid(
                                    message.id,
                                    "receipt does not match canonical consumption",
                                ));
                            }
                        }
                        Reference::Selection {
                            session_id: message.session_id,
                            items: input_ids.iter().copied().map(input_id).collect(),
                        }
                    }
                    _ => {
                        let item = *index
                            .part_item_ids
                            .get(&part.id)
                            .ok_or_else(|| invalid(message.id, "missing part identity"))?;
                        index.insert_owner(message.id, item, turn_id(message.id))?;
                        item_reference(message.session_id, item, None)
                    }
                };
                index.parts.insert(part.id, reference);
            }
        }
    }
    for message in messages
        .iter()
        .filter(|message| message.result() == Some(&MessageResult::Preserved))
    {
        preserved(&mut index, message)?;
    }
    let mut turns = vec![];
    let mut items = vec![];
    let mut placed_inputs = HashSet::new();
    for message in messages {
        if let MessageState::Input { delivery, .. } = &message.state {
            let state = match delivery {
                Delivery::Queued => Some(TurnState::Pending {
                    first_item: input_id(message.id),
                }),
                Delivery::Withdrawn { at } => Some(TurnState::Withdrawn {
                    first_item: input_id(message.id),
                    at: at.clone(),
                }),
                _ => None,
            };
            if let Some(state) = state {
                turns.push(Turn {
                    id: turn_id(message.id),
                    session_id: message.session_id,
                    branch_id: message.branch_id,
                    created_at: message.created_at.clone(),
                    state,
                });
                items.push(input_item(&index, message, turn_id(message.id), 0)?);
                placed_inputs.insert(message.id);
            }
            continue;
        }
        if message.result() == Some(&MessageResult::Preserved) {
            continue;
        }
        let execution = match &message.state {
            MessageState::Assistant { execution } | MessageState::Compaction { execution } => {
                execution
            }
            MessageState::Input { .. } => continue,
        };
        let kind = if matches!(message.state, MessageState::Compaction { .. }) {
            TurnKind::Compaction
        } else {
            TurnKind::Conversation
        };
        let mut position = 0;
        let parent = if kind == TurnKind::Conversation {
            let trigger = index.message(
                message
                    .parent_id
                    .ok_or_else(|| invalid(message.id, "conversation lacks trigger input"))?,
            )?;
            if trigger.session_id != message.session_id
                || trigger.branch_id != message.branch_id
                || !matches!(trigger.delivery(), Some(Delivery::Claimed { by }) if *by == message.id)
            {
                return Err(invalid(
                    message.id,
                    "conversation trigger ownership mismatch",
                ));
            }
            if !placed_inputs.insert(trigger.id) {
                return Err(invalid(trigger.id, "input placed twice"));
            }
            items.push(input_item(&index, trigger, turn_id(message.id), position)?);
            position += 1;
            trigger
                .parent_id
                .map(|id| index.cursor(id, None))
                .transpose()?
        } else {
            message
                .parent_id
                .map(|id| index.cursor(id, None))
                .transpose()?
        };
        let mut consumed = None;
        for part in &message.parts {
            if let PartBody::Received { input_ids } = &part.body {
                for id in input_ids {
                    if !placed_inputs.insert(*id) {
                        return Err(invalid(*id, "input placed twice"));
                    }
                    items.push(input_item(
                        &index,
                        index.message(*id)?,
                        turn_id(message.id),
                        position,
                    )?);
                    position += 1;
                    consumed = Some(input_id(*id));
                }
            } else {
                items.push(Item {
                    id: *index
                        .part_item_ids
                        .get(&part.id)
                        .ok_or_else(|| invalid(message.id, "missing part identity"))?,
                    session_id: message.session_id,
                    turn_id: turn_id(message.id),
                    position,
                    body: body(&index, message, part)?,
                    provider: part.provider.clone(),
                });
                position += 1;
            }
        }
        let state = match execution {
            MessageExecution::Running { started_at, usage } => TurnState::Running {
                execution: kind,
                parent,
                started_at: started_at.clone(),
                usage: *usage,
                consumed_through: consumed,
            },
            MessageExecution::Finished {
                started_at,
                finished_at,
                result: outcome,
                usage,
            } => TurnState::Finished {
                execution: kind,
                parent,
                started_at: started_at.clone(),
                finished_at: finished_at.clone(),
                result: result(outcome)?,
                usage: *usage,
                consumed_through: consumed,
            },
        };
        turns.push(Turn {
            id: turn_id(message.id),
            session_id: message.session_id,
            branch_id: message.branch_id,
            created_at: message.created_at.clone(),
            state,
        });
    }
    if messages.iter().any(|message| {
        matches!(message.state, MessageState::Input { .. }) && !placed_inputs.contains(&message.id)
    }) {
        return Err(AshError::Config(
            "Turn migration: input lacks a canonical stream position".into(),
        ));
    }
    let mut identities = HashSet::new();
    if turns.iter().any(|turn| !identities.insert(turn.id)) {
        return Err(AshError::Config(
            "Turn migration: colliding target turn identities".into(),
        ));
    }
    let mut identities = HashSet::new();
    if items.iter().any(|item| !identities.insert(item.id)) {
        return Err(AshError::Config(
            "Turn migration: colliding target item identities".into(),
        ));
    }
    let branches = branches
        .iter()
        .map(|branch| {
            let boundary = |id| -> Result<TurnCursor> {
                if index.message(id)?.session_id != branch.session_id {
                    return Err(invalid(id, "branch session mismatch"));
                }
                index.cursor(id, None)
            };
            let head = branch
                .head_message_id
                .map(|id| {
                    let message = index.message(id)?;
                    if message.session_id != branch.session_id {
                        return Err(invalid(id, "branch session mismatch"));
                    }
                    if message.is_running() {
                        Ok(ConvertedHead::Running {
                            turn_id: turn_id(id),
                        })
                    } else {
                        Ok(ConvertedHead::Fixed {
                            cursor: boundary(id)?,
                        })
                    }
                })
                .transpose()?;
            Ok(ConvertedBranch {
                id: branch.id,
                session_id: branch.session_id,
                head,
                fork: branch.fork_message_id.map(boundary).transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let unproven_initial_consumption = turns
        .iter()
        .filter(|turn| {
            matches!(
                &turn.state,
                TurnState::Running {
                    execution: TurnKind::Conversation,
                    consumed_through: None,
                    ..
                } | TurnState::Finished {
                    execution: TurnKind::Conversation,
                    consumed_through: None,
                    ..
                }
            )
        })
        .count();
    Ok(Converted {
        turns,
        items,
        branches,
        references: index.references,
        part_references: index.parts,
        part_item_ids: index.part_item_ids,
        unproven_initial_consumption,
    })
}

fn input_item(index: &Index<'_>, message: &Message, owner: TurnId, position: u64) -> Result<Item> {
    let MessageState::Input {
        order,
        mode,
        origin,
        ..
    } = &message.state
    else {
        return Err(invalid(message.id, "expected input"));
    };
    let content = message
        .parts
        .iter()
        .map(|part| content(message.id, &part.body))
        .collect::<Result<Vec<_>>>()?;
    Ok(Item {
        id: input_id(message.id),
        session_id: message.session_id,
        turn_id: owner,
        position,
        body: ItemBody::Message {
            source: index.source(origin)?,
            content,
            submission: Some(Submission {
                original_branch_id: message.branch_id,
                original_mode: *mode,
                queue_order: *order,
                created_at: message.created_at.clone(),
            }),
            reply_to: message
                .reply_to
                .as_ref()
                .map(|reference| index.resolve(reference, false))
                .transpose()?,
        },
        provider: None,
    })
}
fn content(message: MessageId, body: &PartBody) -> Result<MessageContent> {
    match body {
        PartBody::Text { text } => Ok(MessageContent::Text { text: text.clone() }),
        PartBody::Image {
            media_type,
            data,
            alt,
        } => Ok(MessageContent::Image {
            media_type: media_type.clone(),
            data: data.clone(),
            alt: alt.clone(),
        }),
        _ => Err(invalid(message, "input contains non-message content")),
    }
}
fn body(index: &Index<'_>, message: &Message, part: &Part) -> Result<ItemBody> {
    Ok(match &part.body {
        PartBody::Text { .. } | PartBody::Image { .. } => ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![content(message.id, &part.body)?],
            submission: None,
            reply_to: None,
        },
        PartBody::Reasoning {
            text,
            elapsed_seconds,
        } => ItemBody::Reasoning {
            text: text.clone(),
            elapsed_seconds: *elapsed_seconds,
        },
        PartBody::Tool {
            call_id,
            name,
            preview,
            progress,
        } => ItemBody::Tool {
            call_id: call_id.clone(),
            name: name.clone(),
            preview: preview.clone(),
            progress: progress.clone(),
        },
        PartBody::Context { update } => ItemBody::Context {
            update: update.clone(),
        },
        PartBody::ContextBaseline { values, system } => ItemBody::ContextBaseline {
            values: values.clone(),
            system: system.clone(),
        },
        PartBody::ResponseEnd { budget } => ItemBody::ResponseEnd {
            budget: budget.clone(),
        },
        PartBody::ContinuationReset => ItemBody::ContinuationReset,
        PartBody::Summary { progress } => ItemBody::Summary {
            progress: match progress {
                SummaryProgress::Running { started_at } => ItemSummary::Running {
                    started_at: started_at.clone(),
                },
                SummaryProgress::Finished {
                    text,
                    covered_through,
                    covered_part,
                    elapsed_seconds,
                } => ItemSummary::Finished {
                    text: text.clone(),
                    covered: index.summary_cursor(
                        message,
                        part.id,
                        *covered_through,
                        *covered_part,
                    )?,
                    elapsed_seconds: *elapsed_seconds,
                },
                SummaryProgress::Failed {
                    elapsed_seconds,
                    error,
                } => ItemSummary::Failed {
                    elapsed_seconds: *elapsed_seconds,
                    error: error.clone(),
                },
                SummaryProgress::Cancelled { elapsed_seconds } => ItemSummary::Cancelled {
                    elapsed_seconds: *elapsed_seconds,
                },
            },
        },
        PartBody::Received { .. } => {
            return Err(invalid(
                message.id,
                "receipt must expand canonical input items",
            ))
        }
    })
}
fn preserved(index: &mut Index<'_>, message: &Message) -> Result<()> {
    if !matches!(&message.state,
        MessageState::Assistant { execution: MessageExecution::Finished {
            started_at, finished_at, result: MessageResult::Preserved, usage,
        } } if started_at == finished_at && *usage == ash_core::Usage::default()
    ) {
        return Err(invalid(
            message.id,
            "preserved history contains execution facts",
        ));
    }
    let trigger = index.message(
        message
            .parent_id
            .ok_or_else(|| invalid(message.id, "preserved prefix lacks trigger"))?,
    )?;
    let Some(Delivery::Claimed { by }) = trigger.delivery() else {
        return Err(invalid(
            message.id,
            "preserved trigger does not identify an execution",
        ));
    };
    let source = index.message(*by)?;
    if source.session_id != message.session_id
        || trigger.session_id != message.session_id
        || source.parent_id != Some(trigger.id)
        || !matches!(&source.state, MessageState::Assistant {
            execution: MessageExecution::Finished { result, .. }
        } if *result != MessageResult::Preserved)
        || !matches!(
            index.references.get(&source.id),
            Some(Reference::Turn { .. })
        )
        || message.parts.is_empty()
        || message.parts.len() > source.parts.len()
    {
        return Err(invalid(message.id, "unprovable preserved execution prefix"));
    }
    let cloned: HashMap<_, _> = source
        .parts
        .iter()
        .zip(&message.parts)
        .map(|(original, clone)| (original.id, clone.id))
        .collect();
    for (position, (original, clone)) in source.parts.iter().zip(&message.parts).enumerate() {
        let mut expected = original.body.clone();
        if let PartBody::Summary {
            progress:
                SummaryProgress::Finished {
                    covered_through,
                    covered_part,
                    ..
                },
        } = &mut expected
        {
            if *covered_through == source.id {
                *covered_through = message.id;
                if let Some(part) = covered_part {
                    *part = *cloned.get(part).ok_or_else(|| {
                        invalid(message.id, "preserved summary covers discarded content")
                    })?;
                }
            }
        }
        let reference = if let (
            PartBody::Received {
                input_ids: canonical,
            },
            PartBody::Received { input_ids: prefix },
        ) = (&original.body, &clone.body)
        {
            if prefix.is_empty()
                || !canonical.starts_with(prefix)
                || (prefix != canonical && position + 1 != message.parts.len())
            {
                return Err(invalid(
                    message.id,
                    "preserved receipt is not an ordered batch prefix",
                ));
            }
            Reference::Selection {
                session_id: message.session_id,
                items: prefix.iter().copied().map(input_id).collect(),
            }
        } else {
            if expected != clone.body {
                return Err(invalid(
                    message.id,
                    "preserved content differs from its claimed source prefix",
                ));
            }
            index
                .parts
                .get(&original.id)
                .cloned()
                .ok_or_else(|| invalid(message.id, "missing canonical prefix part"))?
        };
        if clone.provider.is_some() {
            return Err(invalid(
                message.id,
                "preserved provider data was not cleared",
            ));
        }
        index.parts.insert(clone.id, reference);
    }
    let last = message
        .parts
        .last()
        .ok_or_else(|| invalid(message.id, "empty preserved prefix"))?;
    let selected = match index.parts.get(&last.id) {
        Some(Reference::Item { target }) => target.item_id,
        Some(Reference::Selection { items, .. }) => *items
            .last()
            .ok_or_else(|| invalid(message.id, "empty preserved receipt"))?,
        _ => return Err(invalid(message.id, "invalid preserved endpoint")),
    };
    index.references.insert(
        message.id,
        Reference::Slice {
            session_id: message.session_id,
            cursor: TurnCursor::ThroughItem {
                turn_id: turn_id(source.id),
                item_id: selected,
            },
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::PartRef;
    use ash_core::{Input, InputMode, QueueOrder, StopReason, Usage};

    fn input(branch: &Branch, text: &str, order: u64) -> Message {
        Message::input(
            MessageId::new(),
            branch.session_id,
            branch.id,
            Input::user(text),
            QueueOrder(order),
            "submitted".into(),
        )
    }
    fn conversation() -> (Branch, Message, Message) {
        let mut branch = Branch::root(BranchId::new(), SessionId::new());
        let mut first = input(&branch, "first input", 1);
        let execution = branch
            .claim(&mut first, MessageId::new(), "2026-11-16T00:00:00Z".into())
            .unwrap();
        (branch, first, execution)
    }
    fn consumed(
        branch: &Branch,
        execution: &Message,
        receipt: &Part,
        text: &str,
        order: u64,
    ) -> Message {
        let mut message = input(branch, text, order);
        message
            .consume(PartRef {
                session_id: branch.session_id,
                message_id: execution.id,
                part_id: receipt.id,
            })
            .unwrap();
        message
    }
    #[test]
    fn preserves_pending_withdrawn_and_original_submission_without_executing_them() {
        let branch = Branch::root(BranchId::new(), SessionId::new());
        let pending = input(&branch, "pending", 1);
        let mut withdrawn = input(&branch, "withdrawn", 2);
        withdrawn.withdraw("withdrawn at".into()).unwrap();
        let converted = convert(vec![pending.clone(), withdrawn.clone()], vec![branch]).unwrap();
        assert_eq!(converted.turns.len(), 2);
        assert_eq!(converted.items.len(), 2);
        assert!(
            matches!(converted.turns[0].state, TurnState::Pending { first_item } if first_item == input_id(pending.id))
        );
        assert!(
            matches!(&converted.turns[1].state, TurnState::Withdrawn { first_item, at } if *first_item == input_id(withdrawn.id) && at == "withdrawn at")
        );
        assert!(
            matches!(&converted.items[0].body, ItemBody::Message { source: MessageSource::User, submission: Some(submission), .. } if submission.original_mode == InputMode::Followup && submission.queue_order == QueueOrder(1))
        );
        assert_eq!(
            converted.part_references[&pending.parts[0].id],
            item_reference(pending.session_id, input_id(pending.id), Some(0))
        );
        assert_eq!(converted.unproven_initial_consumption, 0);
    }
    #[test]
    fn expands_receipts_once_in_receive_order_and_keeps_exact_selection_and_summary_boundary() {
        let (branch, first, mut execution) = conversation();
        let mut receipt = Part::new(PartBody::Received { input_ids: vec![] });
        let earlier = consumed(&branch, &execution, &receipt, "earlier", 3);
        let later = consumed(&branch, &execution, &receipt, "later", 2);
        receipt.body = PartBody::Received {
            input_ids: vec![earlier.id, later.id],
        };
        let before = Part::text("before the batch");
        let summary = Part::new(PartBody::Summary {
            progress: SummaryProgress::Finished {
                text: "summary".into(),
                covered_through: execution.id,
                covered_part: Some(receipt.id),
                elapsed_seconds: 1,
            },
        });
        execution.parts = vec![before.clone(), receipt.clone(), summary.clone()];
        let usage = Usage {
            input_tokens: 23,
            output_tokens: 5,
            generation_ms: 9,
        };
        execution
            .finish(
                MessageResult::Stopped(StopReason::EndTurn),
                "2026-11-16T00:00:01Z".into(),
                usage,
            )
            .unwrap();
        let converted = convert(
            vec![
                first.clone(),
                execution.clone(),
                later.clone(),
                earlier.clone(),
            ],
            vec![branch],
        )
        .unwrap();
        assert_eq!(converted.turns.len(), 1);
        assert_eq!(
            converted
                .items
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            vec![
                input_id(first.id),
                part_id(before.id),
                input_id(earlier.id),
                input_id(later.id),
                part_id(summary.id)
            ]
        );
        assert_eq!(
            converted.part_references[&receipt.id],
            Reference::Selection {
                session_id: first.session_id,
                items: vec![input_id(earlier.id), input_id(later.id)]
            }
        );
        assert!(
            matches!(&converted.turns[0].state, TurnState::Finished { usage: actual, consumed_through: Some(last), .. } if *actual == usage && *last == input_id(later.id))
        );
        assert!(
            matches!(&converted.items[4].body, ItemBody::Summary { progress: ItemSummary::Finished { covered: TurnCursor::ThroughItem { turn_id: owner, item_id: last }, .. } } if *owner == turn_id(execution.id) && *last == input_id(later.id))
        );
        assert_eq!(converted.unproven_initial_consumption, 0);
    }
    #[test]
    fn preserved_receipt_prefix_is_a_slice_not_a_duplicate_turn_or_input_owner() {
        let (mut branch, first, mut execution) = conversation();
        let mut receipt = Part::new(PartBody::Received { input_ids: vec![] });
        let earlier = consumed(&branch, &execution, &receipt, "earlier", 2);
        let later = consumed(&branch, &execution, &receipt, "later", 3);
        receipt.body = PartBody::Received {
            input_ids: vec![earlier.id, later.id],
        };
        let before = Part::text("before");
        execution.parts = vec![
            before.clone(),
            receipt,
            Part::text("not part of the preserved prefix"),
        ];
        execution
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let mut prefix = execution.clone();
        prefix.id = MessageId::new();
        prefix.parts = vec![
            Part::text("before"),
            Part::new(PartBody::Received {
                input_ids: vec![earlier.id],
            }),
        ];
        prefix.state = MessageState::Assistant {
            execution: MessageExecution::Finished {
                started_at: "preserved".into(),
                finished_at: "preserved".into(),
                result: MessageResult::Preserved,
                usage: Usage::default(),
            },
        };
        branch.head_message_id = Some(prefix.id);
        let converted = convert(
            vec![
                prefix.clone(),
                earlier.clone(),
                first.clone(),
                execution.clone(),
                later.clone(),
            ],
            vec![branch],
        )
        .unwrap();
        let expected = TurnCursor::ThroughItem {
            turn_id: turn_id(execution.id),
            item_id: input_id(earlier.id),
        };
        assert_eq!(converted.turns.len(), 1);
        assert_eq!(
            converted.references[&prefix.id],
            Reference::Slice {
                session_id: prefix.session_id,
                cursor: expected
            }
        );
        assert_eq!(
            converted.part_references[&prefix.parts[0].id],
            item_reference(prefix.session_id, part_id(before.id), None)
        );
        assert_eq!(
            converted.part_references[&prefix.parts[1].id],
            Reference::Selection {
                session_id: prefix.session_id,
                items: vec![input_id(earlier.id)]
            }
        );
        assert!(
            matches!(converted.branches[0].head, Some(ConvertedHead::Fixed { cursor }) if cursor == expected)
        );
        assert_eq!(
            converted
                .items
                .iter()
                .filter(|item| item.id == input_id(earlier.id))
                .count(),
            1
        );
        for defect in 0..5 {
            let mut damaged = prefix.clone();
            let mut source = execution.clone();
            match defect {
                0 => {
                    let MessageState::Assistant {
                        execution: MessageExecution::Finished { usage, .. },
                    } = &mut damaged.state
                    else {
                        unreachable!()
                    };
                    usage.input_tokens = 1;
                }
                1 => {
                    let MessageState::Assistant {
                        execution: MessageExecution::Finished { finished_at, .. },
                    } = &mut damaged.state
                    else {
                        unreachable!()
                    };
                    *finished_at = "nonzero duration".into();
                }
                2 => {
                    damaged.parts[0].provider = Some(ash_core::ProviderData {
                        tools_hash: None,
                        route: "fixture".into(),
                        protocol: "fixture".into(),
                        model: "fixture".into(),
                        data: serde_json::json!({}),
                    })
                }
                3 => {
                    source.state = MessageState::Assistant {
                        execution: MessageExecution::Running {
                            started_at: "2026-11-16T00:00:00Z".into(),
                            usage: Usage::default(),
                        },
                    }
                }
                4 => source.parent_id = Some(earlier.id),
                _ => unreachable!(),
            }
            let error = convert(
                vec![
                    damaged,
                    earlier.clone(),
                    first.clone(),
                    source,
                    later.clone(),
                ],
                vec![],
            )
            .err()
            .unwrap()
            .to_string();
            assert!(error.contains("preserved"), "{error}");
        }
        prefix.parts[0] = Part::text("private unprovable body must not appear in the diagnostic");
        let error = convert(vec![prefix, earlier, first, execution, later], vec![])
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("preserved content differs"));
        assert!(!error.contains("private unprovable body"));
    }
    #[test]
    fn empty_failed_compaction_retains_a_real_fixed_end_boundary() {
        let mut branch = Branch::root(BranchId::new(), SessionId::new());
        let mut execution =
            Message::compaction(MessageId::new(), &branch, "2026-11-16T00:00:00Z".into());
        execution
            .finish(
                MessageResult::Failed("preparation".into()),
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        branch.head_message_id = Some(execution.id);
        let converted = convert(vec![execution.clone()], vec![branch]).unwrap();
        assert!(converted.items.is_empty());
        assert_eq!(converted.turns.len(), 1);
        assert!(
            matches!(converted.branches[0].head, Some(ConvertedHead::Fixed { cursor: TurnCursor::EndOfTurn { turn_id: id } }) if id == turn_id(execution.id))
        );
        assert_eq!(converted.unproven_initial_consumption, 0);
    }
    #[test]
    fn preserves_invocation_identity_after_the_sending_session_was_deleted() {
        let branch = Branch::root(BranchId::new(), SessionId::new());
        let mut incoming = input(&branch, "message from deleted sender", 1);
        let source = MessageRef {
            session_id: SessionId::new(),
            message_id: MessageId::new(),
            part_id: Some(PartId::new()),
        };
        if let MessageState::Input { origin, .. } = &mut incoming.state {
            *origin = InputOrigin::Agent {
                source: source.clone(),
            };
        }
        let converted = convert([incoming], [branch]).unwrap();
        assert_eq!(converted.turns.len(), 1);
        assert_eq!(converted.items.len(), 1);
        assert!(matches!(
            &converted.items[0].body,
            ItemBody::Message {
                source: MessageSource::Agent { source: Reference::Invocation { target } },
                ..
            } if target.session_id == source.session_id
                && target.turn_id == turn_id(source.message_id)
                && target.tool_item_id == part_id(source.part_id.unwrap())
        ));
    }
    #[test]
    fn running_claim_is_not_a_fixed_end_or_proven_consumption_and_provenance_can_outlive_a_tool() {
        let (branch, first, execution) = conversation();
        let tool = PartId::new();
        let mut incoming = input(&branch, "trusted tool message", 2);
        if let MessageState::Input { origin, .. } = &mut incoming.state {
            *origin = InputOrigin::Agent {
                source: execution.reference(Some(tool)),
            };
        }
        let converted = convert(vec![first, execution.clone(), incoming], vec![branch]).unwrap();
        assert_eq!(converted.unproven_initial_consumption, 1);
        assert!(
            matches!(converted.branches[0].head, Some(ConvertedHead::Running { turn_id: id }) if id == turn_id(execution.id))
        );
        assert!(converted.items.iter().any(|item| matches!(&item.body, ItemBody::Message { source: MessageSource::Agent { source: Reference::Invocation { target } }, .. } if target.turn_id == turn_id(execution.id) && target.tool_item_id == part_id(tool))));
        assert!(!converted.items.iter().any(|item| item.id == part_id(tool)));
    }
    #[test]
    fn rejects_summary_coverage_outside_its_confirmed_prefix_without_leaking_text() {
        for defect in 0..7 {
            let (_branch, mut first, mut execution) = conversation();
            let (_other_branch, mut other_first, mut other) = conversation();
            other.parts = vec![Part::text("other content")];
            other
                .finish(
                    MessageResult::Cancelled,
                    "2026-11-16T00:00:01Z".into(),
                    Usage::default(),
                )
                .unwrap();
            if defect == 5 {
                other_first.session_id = first.session_id;
                other.session_id = first.session_id;
            }
            let before = Part::text("before");
            let future = Part::text("future");
            let mut summary = Part::new(PartBody::Summary {
                progress: SummaryProgress::Finished {
                    text: "private summary must not leak".into(),
                    covered_through: other.id,
                    covered_part: None,
                    elapsed_seconds: 1,
                },
            });
            let (covered, covered_part) = match defect {
                0 | 5 | 6 => (other.id, None),
                1 => (execution.id, None),
                2 => (execution.id, Some(summary.id)),
                3 => (execution.id, Some(future.id)),
                4 => (other.id, Some(other.parts[0].id)),
                _ => unreachable!(),
            };
            if let PartBody::Summary {
                progress:
                    SummaryProgress::Finished {
                        covered_through,
                        covered_part: selected,
                        ..
                    },
            } = &mut summary.body
            {
                *covered_through = covered;
                *selected = covered_part;
            }
            if defect == 6 {
                first.parent_id = Some(execution.id);
            }
            execution.parts = vec![before, summary, future];
            let error = convert(vec![first, execution, other_first, other], vec![])
                .err()
                .unwrap()
                .to_string();
            let reason = if defect == 6 {
                "reference is not a fixed history boundary"
            } else {
                "summary"
            };
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains("private summary"));
        }
    }
    #[test]
    fn summary_can_cover_a_finished_parent_execution_in_the_same_session() {
        let (mut branch, first, mut ancestor) = conversation();
        ancestor
            .finish(
                MessageResult::Cancelled,
                "2026-11-16T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let mut next = input(&branch, "next trigger", 2);
        let mut execution = branch
            .claim(&mut next, MessageId::new(), "2026-11-16T00:00:02Z".into())
            .unwrap();
        execution.parts.push(Part::new(PartBody::Summary {
            progress: SummaryProgress::Finished {
                text: "parent summary".into(),
                covered_through: ancestor.id,
                covered_part: None,
                elapsed_seconds: 1,
            },
        }));
        let converted =
            convert(vec![first, ancestor.clone(), next, execution], vec![branch]).unwrap();
        assert!(converted
            .items
            .iter()
            .any(|item| matches!(&item.body, ItemBody::Summary {
            progress: ItemSummary::Finished { covered: TurnCursor::EndOfTurn { turn_id: id }, .. }
        } if *id == turn_id(ancestor.id))));
    }
    #[test]
    fn rejects_claimed_and_received_inputs_from_another_branch_of_the_same_session() {
        for claimed in [false, true] {
            let (branch, mut first, mut execution) = conversation();
            let receipt = Part::new(PartBody::Received { input_ids: vec![] });
            let mut supplement = consumed(&branch, &execution, &receipt, "foreign branch input", 2);
            if claimed {
                first.branch_id = BranchId::new();
            } else {
                supplement.branch_id = BranchId::new();
            }
            execution.parts = vec![Part {
                body: PartBody::Received {
                    input_ids: vec![supplement.id],
                },
                ..receipt
            }];
            let error = convert(vec![first, execution, supplement], vec![])
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains("input does not belong to a real execution")
                    || error.contains("canonical consumption"),
                "{error}"
            );
        }
    }
    #[test]
    fn rejects_a_derived_unconfirmed_tool_identity_owned_by_another_output() {
        let (branch, first, mut execution) = conversation();
        let tool: PartId = uuid::Uuid::from(first.id).into();
        let derived = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_OID,
            format!("ash.turn_item.part/{tool}").as_bytes(),
        );
        execution.parts.push(Part {
            id: derived.into(),
            body: PartBody::Text {
                text: "different private output".into(),
            },
            provider: None,
        });
        let mut notice = input(&branch, "notice", 2);
        let MessageState::Input { origin, mode, .. } = &mut notice.state else {
            unreachable!()
        };
        *mode = InputMode::Inject;
        *origin = InputOrigin::Agent {
            source: execution.reference(Some(tool)),
        };
        let error = convert(vec![first, execution, notice], vec![])
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("collides with another canonical identity"));
        assert!(!error.contains("private output"));
    }

    #[test]
    fn maps_cross_namespace_item_identity_collisions_independently_of_input_order() {
        let (_branch, first, mut execution) = conversation();
        execution.parts.push(Part {
            id: uuid::Uuid::from(first.id).into(),
            body: PartBody::Text {
                text: "collision".into(),
            },
            provider: None,
        });
        for records in [
            vec![first.clone(), execution.clone()],
            vec![execution.clone(), first.clone()],
        ] {
            let converted = convert(records, vec![]).unwrap();
            let input = converted.references.get(&first.id).unwrap();
            let output = converted
                .part_references
                .get(&execution.parts[0].id)
                .unwrap();
            assert_ne!(input, output);
            let Reference::Item { target } = output else {
                panic!("expected output Item")
            };
            assert_eq!(
                target.item_id,
                uuid::Uuid::new_v5(
                    &uuid::Uuid::NAMESPACE_OID,
                    format!("ash.turn_item.part/{}", execution.parts[0].id).as_bytes()
                )
                .into()
            );
            assert_eq!(converted.items.len(), 2);
            assert_eq!(
                converted
                    .items
                    .iter()
                    .filter(|item| item.id == input_id(first.id))
                    .count(),
                1
            );
        }
    }
}
