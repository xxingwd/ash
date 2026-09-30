use ash_agent::Session;
use ash_core::{CancellationToken, SessionId, SessionIdentity, Turn, TurnResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) use ash_core::CollaborationLifecycle as Lifecycle;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tree {
    #[serde(skip)]
    pub lifecycle: Lifecycle,
    pub nodes: BTreeMap<SessionId, Node>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub(crate) struct Line {
    pub execution: Option<Execution>,
    pub result: LastResult,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LastResult {
    #[default]
    None,
    Unread(Completion),
    Read(Completion),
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
#[serde(deny_unknown_fields)]
pub(crate) struct Execution {
    pub failure: Option<String>,
    pub id: SessionId,
    pub delivery: Delivery,
    pub replacement: Option<Delivery>,
    #[serde(skip)]
    pub cancellation: CancellationToken,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
    fn result_states_round_trip_and_mark_read_idempotently() {
        let completion = Completion::diagnostic(SessionId::new(), ExecutionStatus::Stopped, "done");
        for (result, stored, unread) in [
            (LastResult::None, serde_json::json!("none"), false),
            (
                LastResult::Unread(completion.clone()),
                serde_json::json!({ "unread": completion }),
                true,
            ),
            (
                LastResult::Read(completion.clone()),
                serde_json::json!({ "read": completion }),
                false,
            ),
        ] {
            let line = Line {
                execution: None,
                result,
            };
            let record = serde_json::to_value(&line).unwrap();
            assert_eq!(
                record,
                serde_json::json!({ "execution": null, "result": stored })
            );
            let mut line: Line = serde_json::from_value(record).unwrap();
            assert_eq!(line.result.is_unread(), unread);
            let before = line.result.get().cloned();
            line.result.mark_read();
            line.result.mark_read();
            assert!(!line.result.is_unread());
            assert_eq!(line.result.get(), before.as_ref());
        }
        assert!(serde_json::from_value::<Line>(serde_json::json!({
            "execution": null, "result": { "unread": null },
        }))
        .is_err());
        assert!(serde_json::from_value::<Line>(serde_json::json!({
            "execution": null,
        }))
        .is_err());
    }

    #[test]
    fn result_state_serialization_contract() {
        let completion = Completion {
            message_id: "receipt-1".into(),
            sender_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
            source: MessageSource::Agent,
            message: "done".into(),
            status: ExecutionStatus::Stopped,
        };
        let lines = [
            LastResult::None,
            LastResult::Unread(completion.clone()),
            LastResult::Read(completion),
        ]
        .map(|result| Line {
            execution: None,
            result,
        });
        insta::assert_json_snapshot!(lines, @r#"
        [
          {
            "execution": null,
            "result": "none"
          },
          {
            "execution": null,
            "result": {
              "unread": {
                "message_id": "receipt-1",
                "sender_id": "00000000-0000-4000-8000-000000000001",
                "source": "agent",
                "message": "done",
                "status": "stopped"
              }
            }
          },
          {
            "execution": null,
            "result": {
              "read": {
                "message_id": "receipt-1",
                "sender_id": "00000000-0000-4000-8000-000000000001",
                "source": "agent",
                "message": "done",
                "status": "stopped"
              }
            }
          }
        ]
        "#);
    }

    #[test]
    fn rejects_unknown_fields_in_nested_state() {
        let root = SessionIdentity::root(SessionId::new());
        let child = root.child();
        let delivery = Delivery {
            id: "delivery".into(),
            sender: root.id(),
            receiver: child.id(),
            message: "work".into(),
        };
        let mut tree = Tree::default();
        tree.nodes.insert(
            child.id(),
            Node {
                identity: child,
                name: "agent".into(),
                profile: "default".into(),
                started: true,
                line: Line {
                    execution: Some(Execution {
                        failure: None,
                        id: SessionId::new(),
                        delivery: delivery.clone(),
                        replacement: Some(Delivery {
                            id: "replacement".into(),
                            ..delivery
                        }),
                        cancellation: CancellationToken::new(),
                    }),
                    result: LastResult::Read(Completion::diagnostic(
                        child.id(),
                        ExecutionStatus::Stopped,
                        "done",
                    )),
                },
                session: None,
            },
        );
        let record = serde_json::to_value(tree).unwrap();
        assert!(serde_json::from_value::<Tree>(record.clone()).is_ok());
        for suffix in [
            "",
            "/identity",
            "/line",
            "/line/execution",
            "/line/execution/delivery",
            "/line/execution/replacement",
            "/line/result/read",
        ] {
            let pointer = format!("/nodes/{}{suffix}", child.id());
            let mut invalid = record.clone();
            invalid
                .pointer_mut(&pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("unknown_field".into(), serde_json::Value::Null);
            assert!(
                serde_json::from_value::<Tree>(invalid).is_err(),
                "{pointer}"
            );
        }
    }
}
