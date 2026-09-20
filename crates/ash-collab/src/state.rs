use ash_agent::{AgentSnapshot, Session};
use ash_core::{CancellationToken, SessionId, SessionIdentity, Turn, TurnResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tree {
    #[serde(skip)]
    pub closing: bool,
    pub nodes: BTreeMap<SessionId, Node>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Node {
    pub identity: SessionIdentity,
    pub name: String,
    pub definition: AgentSnapshot,
    pub started: bool,
    pub line: Line,
    #[serde(skip)]
    pub session: Option<Session>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Line {
    pub execution: Option<Execution>,
    pub result: Option<Completion>,
    pub unread: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Execution {
    pub failure: Option<String>,
    pub id: SessionId,
    pub delivery: Delivery,
    pub replacement: Option<Delivery>,
    #[serde(skip)]
    pub cancellation: CancellationToken,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Delivery {
    pub id: String,
    pub sender: SessionId,
    pub receiver: SessionId,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Stopped,
    Failed,
    Cancelled,
    Truncated,
    Interrupted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MessageSource {
    Agent,
    Runtime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Completion {
    pub message_id: String,
    pub sender_id: SessionId,
    pub source: MessageSource,
    pub message: String,
    pub status: ExecutionStatus,
}

impl Completion {
    pub(crate) fn diagnostic(
        sender_id: SessionId,
        status: ExecutionStatus,
        message: impl Into<String>,
    ) -> Self {
        Self {
            message_id: SessionId::new().to_string(),
            sender_id,
            source: MessageSource::Runtime,
            message: message.into(),
            status,
        }
    }

    pub(crate) fn from_turn(sender: SessionId, turn: Result<&Turn, String>) -> Self {
        let turn = match turn {
            Ok(turn) => turn,
            Err(error) => return Self::diagnostic(sender, ExecutionStatus::Failed, error),
        };
        let last = turn
            .steps
            .iter()
            .rev()
            .flat_map(|step| step.items.iter().rev())
            .find_map(|item| match item {
                ash_core::Item::Text(text) if !text.trim().is_empty() => Some(text.clone()),
                _ => None,
            });
        let (status, diagnostic) = match &turn.result {
            TurnResult::Stopped(ash_core::StopReason::MaxTokens) => (
                ExecutionStatus::Truncated,
                Some("Agent reached its output limit.".into()),
            ),
            TurnResult::Stopped(_) => (ExecutionStatus::Stopped, None),
            TurnResult::Failed(error) => (
                ExecutionStatus::Failed,
                Some(format!("Agent failed: {error}")),
            ),
            TurnResult::Cancelled => (
                ExecutionStatus::Cancelled,
                Some("Agent was cancelled; existing side effects were not rolled back.".into()),
            ),
            TurnResult::Truncated => (
                ExecutionStatus::Truncated,
                Some("Agent output was truncated.".into()),
            ),
        };
        if let Some(diagnostic) = diagnostic {
            return Self::diagnostic(
                sender,
                status,
                match last {
                    Some(text) => format!("{diagnostic}\nLast text: {text}"),
                    None => diagnostic,
                },
            );
        }
        match last {
            Some(message) => Self {
                message_id: SessionId::new().to_string(),
                sender_id: sender,
                source: MessageSource::Agent,
                message,
                status,
            },
            None => Self::diagnostic(sender, status, "Agent stopped without a text message."),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    Running,
    Unread,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWork {
    pub owner_id: SessionId,
    pub agent_id: SessionId,
    pub state: PendingState,
}

pub fn pending_notice(pending: &[PendingWork]) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    let details = pending
        .iter()
        .map(|work| {
            let target = format!("agent_id={}", work.agent_id);
            let state = match work.state {
                PendingState::Running => "running",
                PendingState::Unread => "stopped with an unread result",
            };
            format!("{target}: {state}; owner_id={}", work.owner_id)
        })
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!("Uncollected collaboration work:\n{details}\nEach owner must receive its work with receive. A running target may still be working or waiting; this snapshot does not imply a deadlock."))
}

impl Tree {
    pub fn line(&self, target: &SessionId) -> &Line {
        &self.nodes[target].line
    }

    pub fn line_mut(&mut self, target: &SessionId) -> &mut Line {
        &mut self.nodes.get_mut(target).expect("validated target").line
    }
}
