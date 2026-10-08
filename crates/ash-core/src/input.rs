use serde::{Deserialize, Serialize};

use crate::{ExecutionStatus, Input, SessionId, SessionIdentity, Turn, TurnId, TurnResult};

/// Stable across delivery retries; one completed child turn produces one result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryId {
    pub session: SessionId,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionInput {
    User {
        input: Input,
    },
    Agent {
        sender: SessionIdentity,
        input: Input,
    },
    ChildResult {
        agent: String,
        result: SessionOutput,
    },
}

impl SessionInput {
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::User { input } | Self::Agent { input, .. } => input.text(),
            Self::ChildResult { agent, result } => format!("Agent {agent}:\n{}", result.text),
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
                    "<agent_message sender=\"{}\">",
                    sender.id()
                ))];
                content.extend(input.content.iter().cloned());
                content.push(crate::Content::Text("</agent_message>".into()));
                Cow::Owned(Input { content })
            }
            Self::ChildResult { .. } => Cow::Owned(Input::user(format!(
                "<child_result>\n{}\n</child_result>",
                serde_json::to_string(self).expect("child result is serializable")
            ))),
        }
    }

    #[must_use]
    pub const fn delivery_id(&self) -> Option<DeliveryId> {
        match self {
            Self::ChildResult { result, .. } => Some(result.id),
            Self::User { .. } | Self::Agent { .. } => None,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::User { input } | Self::Agent { input, .. } => input.is_empty(),
            Self::ChildResult { agent, result } => {
                agent.trim().is_empty() || result.text.trim().is_empty()
            }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedInput {
    pub id: TurnId,
    pub input: SessionInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionOutput {
    pub id: DeliveryId,
    pub turn: TurnId,
    pub status: ExecutionStatus,
    pub text: String,
}

impl SessionOutput {
    #[must_use]
    pub fn from_turn(session: SessionId, sequence: u64, turn: &Turn) -> Self {
        let last = turn
            .items()
            .filter_map(crate::Item::text)
            .filter(|text| !text.trim().is_empty())
            .last();
        Self::from_result(
            DeliveryId { session, sequence },
            turn.id,
            &turn.result,
            last,
        )
    }

    #[must_use]
    pub fn from_result(
        id: DeliveryId,
        turn: TurnId,
        result: &TurnResult,
        last: Option<&str>,
    ) -> Self {
        let (status, diagnostic) = match result {
            TurnResult::Stopped(crate::StopReason::MaxTokens) | TurnResult::Truncated => (
                ExecutionStatus::Truncated,
                Some("Agent output was truncated.".to_string()),
            ),
            TurnResult::Stopped(_) => (ExecutionStatus::Stopped, None),
            TurnResult::Cancelled => (
                ExecutionStatus::Cancelled,
                Some(
                    "Agent was cancelled; existing side effects were not rolled back.".to_string(),
                ),
            ),
            TurnResult::Interrupted => (
                ExecutionStatus::Interrupted,
                Some(
                    "Agent execution was interrupted; existing side effects were not rolled back."
                        .to_string(),
                ),
            ),
            TurnResult::Failed(error) => (
                ExecutionStatus::Failed,
                Some(format!("Agent failed: {error}")),
            ),
        };
        let text = match (diagnostic, last) {
            (Some(diagnostic), Some(text)) => format!("{diagnostic}\nLast text: {text}"),
            (Some(diagnostic), None) => diagnostic,
            (None, Some(text)) => text.to_string(),
            (None, None) => "Agent stopped without a text message.".to_string(),
        };
        Self {
            id,
            turn,
            status,
            text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Content, Item, Step, StopReason};
    use std::sync::Arc;

    #[test]
    fn agent_messages_preserve_images_and_keep_source_tags_out_of_display_text() {
        let image = Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        };
        let input = SessionInput::Agent {
            sender: SessionIdentity::root(SessionId::new()),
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
                sender,
                input: "task".into(),
            },
            SessionInput::ChildResult {
                agent: "worker".into(),
                result: SessionOutput::from_result(
                    DeliveryId {
                        session: sender.child().id(),
                        sequence: 1,
                    },
                    TurnId::new(),
                    &TurnResult::Interrupted,
                    None,
                ),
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
    fn settled_outputs_keep_last_committed_text_and_terminal_diagnostics() {
        let session = SessionId::new();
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
        assert_eq!(SessionOutput::from_turn(session, 1, &turn).text, "last");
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
            let output = SessionOutput::from_turn(session, 1, &turn);
            assert_eq!(output.status, status);
            assert!(output.text.ends_with("Last text: last"));
        }
    }
}
