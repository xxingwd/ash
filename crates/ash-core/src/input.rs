use serde::{Deserialize, Serialize};

use crate::{
    ExecutionStatus, Input, MessageId, SessionId, SessionIdentity, SubmissionId, Turn, TurnId,
    TurnResult,
};

/// Stable sender identity and the name used when the message was accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSender {
    pub session_id: SessionId,
    pub name: String,
}

impl From<SessionIdentity> for AgentSender {
    fn from(identity: SessionIdentity) -> Self {
        Self {
            session_id: identity.id(),
            name: if identity.is_root() {
                "root".into()
            } else {
                identity.id().to_string()
            },
        }
    }
}

impl<'de> Deserialize<'de> for AgentSender {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Current {
            session_id: SessionId,
            name: String,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Current(Current),
            Legacy(SessionIdentity),
        }
        Ok(match Stored::deserialize(deserializer)? {
            Stored::Current(current) => Self {
                session_id: current.session_id,
                name: current.name,
            },
            Stored::Legacy(identity) => identity.into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionInput {
    User {
        input: Input,
    },
    Agent {
        sender: AgentSender,
        input: Input,
    },
    /// Readable legacy result; its missing sender identity is never inferred.
    ChildResult {
        agent: String,
        result: SessionOutput,
    },
    System {
        agent: AgentSender,
        status: ExecutionStatus,
        diagnostic: String,
    },
}

impl SessionInput {
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::User { input } | Self::Agent { input, .. } => input.text(),
            Self::ChildResult { agent, result } => {
                format!("Legacy agent {agent}:\n{}", result.text)
            }
            Self::System {
                agent,
                status,
                diagnostic,
            } => format!(
                "System notification for {} [{}] ({status:?}):\n{diagnostic}",
                agent.name, agent.session_id
            ),
        }
    }

    #[must_use]
    pub fn input(&self) -> Input {
        self.model_input().into_owned()
    }

    pub fn model_input(&self) -> std::borrow::Cow<'_, Input> {
        use std::borrow::Cow;
        match self {
            Self::User { input } => Cow::Borrowed(input),
            Self::Agent { sender, input } => {
                let mut content = vec![crate::Content::Text(format!(
                    "<agent_message sender={}>",
                    serde_json::to_string(sender).unwrap_or_default()
                ))];
                content.extend(input.content.iter().cloned());
                content.push(crate::Content::Text("</agent_message>".into()));
                Cow::Owned(Input { content })
            }
            Self::ChildResult { .. } => Cow::Owned(Input::user(format!(
                "<child_result>\n{}\n</child_result>",
                serde_json::to_string(self).expect("legacy result is serializable")
            ))),
            Self::System { .. } => Cow::Owned(Input::user(format!(
                "<system_notification>\n{}\n</system_notification>",
                serde_json::to_string(self).expect("system notification is serializable")
            ))),
        }
    }

    /// Identity used for targeted inbox consumption; legacy reports have none.
    pub fn sender_id(&self) -> Option<SessionId> {
        match self {
            Self::Agent { sender, .. } => Some(sender.session_id),
            Self::System { agent, .. } => Some(agent.session_id),
            Self::User { .. } | Self::ChildResult { .. } => None,
        }
    }

    pub fn display_text(&self) -> String {
        match self {
            Self::User { .. } => self.text(),
            Self::Agent { sender, .. } => format!(
                "Agent {} [{}]:\n{}",
                sender.name,
                sender.session_id,
                self.text()
            ),
            Self::ChildResult { .. } | Self::System { .. } => self.text(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::User { input } | Self::Agent { input, .. } => input.is_empty(),
            Self::ChildResult { agent, result } => {
                agent.trim().is_empty() || result.text.trim().is_empty()
            }
            Self::System { diagnostic, .. } => diagnostic.trim().is_empty(),
        }
    }
}

impl<T: Into<Input>> From<T> for SessionInput {
    fn from(input: T) -> Self {
        Self::User {
            input: input.into(),
        }
    }
}

/// The communication payload. SessionInput remains the history API name.
pub type Message = SessionInput;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedMessage {
    pub id: MessageId,
    pub message: Message,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<SubmissionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedInput {
    pub id: TurnId,
    pub input: SessionInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
// Older journals included delivery metadata; deserialize it as an unknown field.
pub struct SessionOutput {
    pub turn: TurnId,
    pub status: ExecutionStatus,
    pub text: String,
}

impl SessionOutput {
    #[must_use]
    pub fn from_turn(turn: &Turn) -> Self {
        let last = turn
            .items()
            .filter_map(crate::Item::text)
            .filter(|text| !text.trim().is_empty())
            .last();
        Self::from_result(turn.id, &turn.result, last)
    }

    #[must_use]
    pub fn from_result(turn: TurnId, result: &TurnResult, last: Option<&str>) -> Self {
        let diagnostic = match result {
            TurnResult::Stopped(crate::StopReason::MaxTokens) | TurnResult::Truncated => {
                Some("Agent output was truncated.".to_string())
            }
            TurnResult::Stopped(_) | TurnResult::Yielded => None,
            TurnResult::Cancelled => {
                Some("Agent was cancelled; existing side effects were not rolled back.".to_string())
            }
            TurnResult::Interrupted => Some(
                "Agent execution was interrupted; existing side effects were not rolled back."
                    .to_string(),
            ),
            TurnResult::Failed(error) => Some(format!("Agent failed: {error}")),
        };
        let text = match (diagnostic, last) {
            (Some(diagnostic), Some(text)) => format!("{diagnostic}\nLast text: {text}"),
            (Some(diagnostic), None) => diagnostic,
            (None, Some(text)) => text.to_string(),
            (None, None) => "Agent stopped without a text message.".to_string(),
        };
        Self {
            turn,
            status: result.into(),
            text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, Item, SessionId, Step, StopReason};
    use std::sync::Arc;

    #[test]
    fn agent_messages_preserve_images_and_keep_source_tags_out_of_display_text() {
        let image = Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        let input = SessionInput::Agent {
            sender: SessionIdentity::root(SessionId::new()).into(),
            input: Input {
                content: vec![Content::Text("inspect".into()), image.clone()],
            },
        };
        let model_input = input.input();
        assert_eq!(model_input.content[2], image);
        assert!(model_input.text().starts_with("<agent_message sender="));
        assert_eq!(input.text(), "inspect\n[image: image/png]");
    }

    #[test]
    fn structured_inputs_round_trip_and_reject_unknown_fields() {
        let sender = SessionIdentity::root(SessionId::new());
        for input in [
            SessionInput::from("user input"),
            SessionInput::Agent {
                sender: sender.into(),
                input: "task".into(),
            },
            SessionInput::ChildResult {
                agent: "worker".into(),
                result: SessionOutput::from_result(TurnId::new(), &TurnResult::Interrupted, None),
            },
        ] {
            let record = serde_json::to_value(&input).unwrap();
            assert_eq!(
                serde_json::from_value::<SessionInput>(record.clone()).unwrap(),
                input
            );
            let mut invalid = record;
            invalid
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), serde_json::Value::Null);
            assert!(serde_json::from_value::<SessionInput>(invalid).is_err());
        }
    }

    #[test]
    fn legacy_result_ids_are_read_but_not_written() {
        let output = SessionOutput::from_result(TurnId::new(), &TurnResult::Interrupted, None);
        let mut stored = serde_json::to_value(&output).unwrap();
        assert!(stored.get("id").is_none());
        stored["id"] = serde_json::json!({"session": SessionId::new(), "sequence": 1});
        assert_eq!(
            serde_json::from_value::<SessionOutput>(stored).unwrap(),
            output
        );
    }

    #[test]
    fn settled_outputs_keep_last_committed_text_and_terminal_diagnostics() {
        let mut turn = Turn {
            id: TurnId::new(),
            input: "task".into(),
            steps: vec![Arc::new(Step {
                items: vec![
                    Item::Text("earlier".into()),
                    Item::Text("last".into()),
                    Item::Text(" ".into()),
                ],
            })],
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: Default::default(),
        };
        assert_eq!(SessionOutput::from_turn(&turn).text, "last");
        for (result, status) in [
            (TurnResult::Cancelled, ExecutionStatus::Cancelled),
            (TurnResult::Interrupted, ExecutionStatus::Interrupted),
            (TurnResult::Failed("failed".into()), ExecutionStatus::Failed),
            (
                TurnResult::Stopped(StopReason::MaxTokens),
                ExecutionStatus::Truncated,
            ),
        ] {
            turn.result = result;
            let output = SessionOutput::from_turn(&turn);
            assert_eq!(output.status, status);
            assert!(output.text.ends_with("Last text: last"));
        }
    }
}
