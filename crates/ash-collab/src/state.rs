use ash_agent::Session;
use ash_core::{CancellationToken, SessionId, SessionIdentity, Turn, TurnResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tree {
    #[serde(skip)]
    pub lifecycle: Lifecycle,
    pub nodes: BTreeMap<SessionId, Node>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    #[default]
    Open,
    Closing,
    Unavailable,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Node {
    pub identity: SessionIdentity,
    pub name: String,
    pub profile: String,
    pub started: bool,
    pub line: Line,
    #[serde(skip)]
    pub session: Option<Session>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Line {
    pub execution: Option<Execution>,
    #[serde(flatten)]
    pub result: LastResult,
}

#[derive(Clone, Default, Deserialize)]
#[serde(try_from = "StoredResult")]
pub(crate) enum LastResult {
    #[default]
    None,
    Unread(Completion),
    Read(Completion),
}

// Keep the existing state.json shape while rejecting impossible result states.
#[derive(Serialize, Deserialize)]
struct StoredResult<T = Completion> {
    result: Option<T>,
    unread: bool,
}

impl TryFrom<StoredResult> for LastResult {
    type Error = &'static str;

    fn try_from(stored: StoredResult) -> Result<Self, Self::Error> {
        match (stored.result, stored.unread) {
            (None, false) => Ok(Self::None),
            (Some(result), true) => Ok(Self::Unread(result)),
            (Some(result), false) => Ok(Self::Read(result)),
            (None, true) => Err("unread persisted line has no result"),
        }
    }
}

impl Serialize for LastResult {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StoredResult {
            result: self.get(),
            unread: self.is_unread(),
        }
        .serialize(serializer)
    }
}

impl LastResult {
    pub fn get(&self) -> Option<&Completion> {
        match self {
            Self::None => None,
            Self::Unread(result) | Self::Read(result) => Some(result),
        }
    }

    pub fn is_unread(&self) -> bool {
        matches!(self, Self::Unread(_))
    }

    pub fn mark_read(&mut self) {
        *self = match std::mem::take(self) {
            Self::Unread(result) => Self::Read(result),
            other => other,
        };
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_states_preserve_the_existing_disk_format() {
        let completion = Completion::diagnostic(SessionId::new(), ExecutionStatus::Stopped, "done");
        for (result, unread) in [
            (None, false),
            (Some(completion.clone()), true),
            (Some(completion), false),
        ] {
            let stored =
                serde_json::json!({ "execution": null, "result": result, "unread": unread });
            let mut line: Line = serde_json::from_value(stored.clone()).unwrap();
            assert_eq!(serde_json::to_value(&line).unwrap(), stored);
            assert_eq!(line.result.is_unread(), unread);
            line.result.mark_read();
            line.result.mark_read();
            assert!(!line.result.is_unread());
            assert_eq!(
                serde_json::to_value(line).unwrap()["result"],
                stored["result"]
            );
        }
        assert!(serde_json::from_value::<Line>(serde_json::json!({
            "execution": null, "result": null, "unread": true,
        }))
        .is_err());
    }
}
