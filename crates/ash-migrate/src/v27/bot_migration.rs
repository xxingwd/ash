//! Offline Bot and channel facts; this never runs a scheduler or delivery worker.
use crate::legacy::{InputOrigin, Message, MessageState};
use crate::{turn_migration::Converted, Project, Session};
use ash_core::{AshError, ItemId, MessageId, ProjectId, Reference, SessionId};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bot {
    pub session_id: SessionId,
    pub enabled: bool,
    pub creation_spec: Value,
    pub model_override: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub project_id: ProjectId,
    pub bot_id: Option<SessionId>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Grant {
    pub bot_id: SessionId,
    pub project_id: ProjectId,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Channel {
    pub id: String,
    pub bot_id: SessionId,
    pub config: Value,
    pub enabled: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChannelInput<I> {
    pub input_id: I,
    pub channel_id: String,
    pub external_id: String,
    pub sender: String,
    pub conversation: String,
    pub reply_context: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Task<I> {
    pub task_input_id: I,
    pub channel_input_id: I,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Delivery<I> {
    pub id: String,
    pub channel_id: String,
    pub input_id: I,
    pub external_id: String,
    pub conversation: String,
    pub reply_context: Option<String>,
    pub sequence: u64,
    pub text: String,
    pub state: String,
    pub attempts: u64,
    pub receipt: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub account_id: String,
    pub cursor: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Bots<I> {
    pub bots: Vec<Bot>,
    pub workspaces: Vec<Workspace>,
    pub allowed_projects: Vec<Grant>,
    pub channels: Vec<Channel>,
    pub inputs: Vec<ChannelInput<I>>,
    pub tasks: Vec<Task<I>>,
    pub deliveries: Vec<Delivery<I>>,
    pub cursors: Vec<Cursor>,
}
impl<I> Default for Bots<I> {
    fn default() -> Self {
        Self {
            bots: Vec::new(),
            workspaces: Vec::new(),
            allowed_projects: Vec::new(),
            channels: Vec::new(),
            inputs: Vec::new(),
            tasks: Vec::new(),
            deliveries: Vec::new(),
            cursors: Vec::new(),
        }
    }
}
pub(crate) type SourceBots = Bots<MessageId>;
pub(crate) type TargetBots = Bots<ItemId>;

fn invalid() -> AshError {
    AshError::Config("bot migration could not prove stored associations".into())
}

pub(crate) fn convert(
    source: SourceBots,
    sessions: &[Session],
    projects: &[Project],
    messages: &[Message],
    converted: &Converted,
) -> Result<TargetBots, AshError> {
    let sessions: HashMap<_, _> = sessions.iter().map(|s| (s.id, s)).collect();
    let projects: HashSet<_> = projects.iter().map(|p| p.id).collect();
    let bots: HashSet<_> = source.bots.iter().map(|b| b.session_id).collect();
    let channels: HashSet<_> = source.channels.iter().map(|c| c.id.as_str()).collect();
    let facts: HashMap<_, _> = messages.iter().map(|m| (m.id, m)).collect();
    let item_sessions: HashMap<_, _> = converted
        .items
        .iter()
        .map(|item| (item.id, item.session_id))
        .collect();
    if source.bots.iter().any(|bot| {
        !sessions
            .get(&bot.session_id)
            .is_some_and(|s| s.id == s.root_id && s.parent_id.is_none())
    }) || source.workspaces.iter().any(|w| {
        !projects.contains(&w.project_id) || w.bot_id.is_some_and(|id| !bots.contains(&id))
    }) || source
        .allowed_projects
        .iter()
        .any(|g| !bots.contains(&g.bot_id) || !projects.contains(&g.project_id))
        || source.channels.iter().any(|c| !bots.contains(&c.bot_id))
    {
        return Err(invalid());
    }
    let resolve = |id: MessageId| -> Result<ItemId, AshError> {
        let msg = facts.get(&id).ok_or_else(invalid)?;
        if !matches!(msg.state, MessageState::Input { .. }) {
            return Err(invalid());
        }
        match converted.references.get(&id) {
            Some(Reference::Item { target })
                if target.session_id == msg.session_id
                    && target.content_index.is_none()
                    && item_sessions.get(&target.item_id) == Some(&msg.session_id) =>
            {
                Ok(target.item_id)
            }
            _ => Err(invalid()),
        }
    };
    let inputs: HashMap<_, _> = source.inputs.iter().map(|i| (i.input_id, i)).collect();
    for input in &source.inputs {
        let msg = facts.get(&input.input_id).ok_or_else(invalid)?;
        if !channels.contains(input.channel_id.as_str())
            || !bots.contains(&msg.session_id)
            || !matches!(&msg.state, MessageState::Input { origin:InputOrigin::Channel {channel_id,sender},..} if *channel_id==input.channel_id && *sender==input.sender)
        {
            return Err(invalid());
        }
        resolve(input.input_id)?;
    }
    for task in &source.tasks {
        let input = inputs.get(&task.channel_input_id).ok_or_else(invalid)?;
        let request = facts.get(&input.input_id).ok_or_else(invalid)?;
        let msg = facts.get(&task.task_input_id).ok_or_else(invalid)?;
        let child = sessions.get(&msg.session_id).ok_or_else(invalid)?;
        if child.parent_id != Some(request.session_id)
            || child.root_id != request.session_id
            || !matches!(&msg.state, MessageState::Input { origin: InputOrigin::Agent { source }, .. } if source.session_id == request.session_id)
        {
            return Err(invalid());
        }
        resolve(task.task_input_id)?;
    }
    for delivery in &source.deliveries {
        let input = inputs.get(&delivery.input_id).ok_or_else(invalid)?;
        if delivery.channel_id != input.channel_id
            || delivery.external_id != input.external_id
            || delivery.conversation != input.conversation
            || delivery.reply_context != input.reply_context
        {
            return Err(invalid());
        }
    }
    Ok(Bots {
        bots: source.bots,
        workspaces: source.workspaces,
        allowed_projects: source.allowed_projects,
        channels: source.channels,
        inputs: source
            .inputs
            .into_iter()
            .map(|i| {
                Ok(ChannelInput {
                    input_id: resolve(i.input_id)?,
                    channel_id: i.channel_id,
                    external_id: i.external_id,
                    sender: i.sender,
                    conversation: i.conversation,
                    reply_context: i.reply_context,
                })
            })
            .collect::<Result<_, AshError>>()?,
        tasks: source
            .tasks
            .into_iter()
            .map(|t| {
                Ok(Task {
                    task_input_id: resolve(t.task_input_id)?,
                    channel_input_id: resolve(t.channel_input_id)?,
                })
            })
            .collect::<Result<_, AshError>>()?,
        deliveries: source
            .deliveries
            .into_iter()
            .map(|d| {
                Ok(Delivery {
                    id: d.id,
                    channel_id: d.channel_id,
                    input_id: resolve(d.input_id)?,
                    external_id: d.external_id,
                    conversation: d.conversation,
                    reply_context: d.reply_context,
                    sequence: d.sequence,
                    text: d.text,
                    state: d.state,
                    attempts: d.attempts,
                    receipt: d.receipt,
                    error: d.error,
                    created_at: d.created_at,
                    updated_at: d.updated_at,
                })
            })
            .collect::<Result<_, AshError>>()?,
        cursors: source.cursors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::Branch;
    use ash_agent::AgentConfig;
    use ash_core::{BranchId, Input, ModelId, QueueOrder};

    fn fixture() -> (SourceBots, Session, Project, Message, Converted) {
        let session_id = SessionId::new();
        let project_id = ProjectId::new();
        let branch = Branch::root(BranchId::new(), session_id);
        let session = Session {
            id: session_id,
            project_id,
            parent_id: None,
            root_id: session_id,
            selected_branch_id: branch.id,
            name: "bot".into(),
            title: None,
            config: AgentConfig::new(ModelId::new("provider/model"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            created_at: "created".into(),
            updated_at: "updated".into(),
        };
        let project = Project {
            id: project_id,
            directory: "/fixture/not-accessed".into(),
            name: None,
            archived: false,
        };
        let mut input = Message::input(
            MessageId::new(),
            session_id,
            branch.id,
            Input::user("hello"),
            QueueOrder(1),
            "created".into(),
        );
        if let MessageState::Input { origin, .. } = &mut input.state {
            *origin = InputOrigin::Channel {
                channel_id: "channel".into(),
                sender: "alice".into(),
            };
        }
        let converted = crate::turn_migration::convert([input.clone()], [branch]).unwrap();
        let source = SourceBots {
            bots: vec![Bot {
                session_id,
                enabled: false,
                creation_spec: serde_json::json!({"private":{"fingerprint":"retained"}}),
                model_override: Some("override".into()),
            }],
            workspaces: vec![Workspace {
                project_id,
                bot_id: Some(session_id),
            }],
            allowed_projects: vec![Grant {
                bot_id: session_id,
                project_id,
            }],
            channels: vec![Channel {
                id: "channel".into(),
                bot_id: session_id,
                config: serde_json::json!({"private":"secret"}),
                enabled: false,
            }],
            inputs: vec![ChannelInput {
                input_id: input.id,
                channel_id: "channel".into(),
                external_id: "external".into(),
                sender: "alice".into(),
                conversation: "room".into(),
                reply_context: Some("reply".into()),
            }],
            tasks: vec![],
            deliveries: vec![Delivery {
                id: "delivery".into(),
                channel_id: "channel".into(),
                input_id: input.id,
                external_id: "external".into(),
                conversation: "room".into(),
                reply_context: Some("reply".into()),
                sequence: 3,
                text: "answer".into(),
                state: "unknown".into(),
                attempts: 4,
                receipt: Some("receipt".into()),
                error: Some("error".into()),
                created_at: "old".into(),
                updated_at: "new".into(),
            }],
            cursors: vec![Cursor {
                account_id: "account".into(),
                cursor: "opaque cursor".into(),
            }],
        };
        (source, session, project, input, converted)
    }
    #[test]
    fn preserves_channel_metadata_and_canonical_input_identity() {
        let (source, session, project, input, converted) = fixture();
        let target = convert(
            source.clone(),
            &[session],
            &[project],
            std::slice::from_ref(&input),
            &converted,
        )
        .unwrap();
        assert_eq!(target.bots, source.bots);
        assert_eq!(target.workspaces, source.workspaces);
        assert_eq!(target.allowed_projects, source.allowed_projects);
        assert_eq!(target.channels, source.channels);
        assert_eq!(
            target.inputs[0].input_id,
            ItemId::from(uuid::Uuid::from(input.id))
        );
        assert_eq!(target.deliveries[0].input_id, target.inputs[0].input_id);
        assert_eq!(target.deliveries[0].state, "unknown");
        assert_eq!(target.deliveries[0].attempts, 4);
        assert_eq!(target.cursors, source.cursors);
    }
    #[test]
    fn rejects_tampered_sender_and_delivery_route_without_exposing_payload() {
        let (source, session, project, input, converted) = fixture();
        for delivery in [false, true] {
            let mut bad = source.clone();
            if delivery {
                bad.deliveries[0].conversation = "wrong".into();
            } else {
                bad.inputs[0].sender = "wrong".into();
            }
            let err = convert(
                bad,
                std::slice::from_ref(&session),
                std::slice::from_ref(&project),
                std::slice::from_ref(&input),
                &converted,
            )
            .unwrap_err()
            .to_string();
            assert!(!err.contains("secret"));
        }
    }
    #[test]
    fn historical_input_is_not_reassigned_to_a_rebound_channel_bot() {
        let (mut source, session, project, input, converted) = fixture();
        let mut other = session.clone();
        other.id = SessionId::new();
        other.root_id = other.id;
        other.selected_branch_id = BranchId::new();
        source.bots.push(Bot {
            session_id: other.id,
            enabled: false,
            creation_spec: serde_json::json!({}),
            model_override: None,
        });
        source.channels[0].bot_id = other.id;
        let target = convert(
            source,
            &[session, other],
            &[project],
            std::slice::from_ref(&input),
            &converted,
        )
        .unwrap();
        assert_eq!(
            target.inputs[0].input_id,
            ItemId::from(uuid::Uuid::from(input.id))
        );
    }
    #[test]
    fn claimed_and_consumed_channel_inputs_keep_their_original_ids() {
        use crate::legacy::PartRef;
        use crate::legacy::{Part, PartBody};
        for consumed in [false, true] {
            let (mut source, session, project, mut input, _) = fixture();
            let mut branch = Branch::root(session.selected_branch_id, session.id);
            let messages = if consumed {
                let mut trigger = Message::input(
                    MessageId::new(),
                    session.id,
                    branch.id,
                    Input::user("trigger"),
                    QueueOrder(2),
                    "created".into(),
                );
                let mut running = branch
                    .claim(&mut trigger, MessageId::new(), "started".into())
                    .unwrap();
                let receipt = Part::new(PartBody::Received {
                    input_ids: vec![input.id],
                });
                input
                    .consume(PartRef {
                        session_id: session.id,
                        message_id: running.id,
                        part_id: receipt.id,
                    })
                    .unwrap();
                running.parts.push(receipt);
                vec![trigger, running, input.clone()]
            } else {
                let running = branch
                    .claim(&mut input, MessageId::new(), "started".into())
                    .unwrap();
                vec![input.clone(), running]
            };
            let converted = crate::turn_migration::convert(&messages, &[branch]).unwrap();
            source.deliveries.clear();
            let target = convert(source, &[session], &[project], &messages, &converted).unwrap();
            assert_eq!(
                target.inputs[0].input_id,
                ItemId::from(uuid::Uuid::from(input.id))
            );
        }
    }
    #[test]
    fn rejects_missing_input_instead_of_creating_a_new_identity() {
        let (mut source, session, project, input, converted) = fixture();
        source.inputs[0].input_id = MessageId::new();
        assert!(convert(source, &[session], &[project], &[input], &converted).is_err());
    }
}
