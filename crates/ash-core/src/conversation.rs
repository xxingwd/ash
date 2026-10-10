use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{Content, StopReason, ToolCallId, ToolOutput, TurnId};

const MAX_COMPACT_TOOL_OUTPUT_CHARS: usize = 8 * 1024;
const COMPACT_TOOL_OUTPUT_TRUNCATED: &str = "\n... tool output truncated ...";
const COMPACT_TOOL_OUTPUT_TAIL_CHARS: usize = 2 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub content: Vec<Content>,
}

impl Input {
    #[must_use]
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            content: vec![Content::Text(text.into())],
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
            || self.content.iter().all(|content| match content {
                Content::Text(text) => text.trim().is_empty(),
                Content::Image { data, .. } => data.is_empty(),
            })
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .map(Content::display_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.content.iter().find_map(|content| match content {
            Content::Text(text) if !text.trim().is_empty() => Some(text.as_str()),
            Content::Text(_) | Content::Image { .. } => None,
        })
    }
}

impl From<String> for Input {
    fn from(value: String) -> Self {
        Self::user(value)
    }
}

impl From<&str> for Input {
    fn from(value: &str) -> Self {
        Self::user(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: serde_json::Value,
    pub result: Result<ToolOutput, String>,
}

/// Opaque continuation data. Only its originating protocol and model interpret it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continuation {
    pub protocol: String,
    pub model: String,
    pub data: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Item {
    Text(String),
    Thought { text: String, elapsed_seconds: u64 },
    ToolCall(ToolCall),
    Continuation(Continuation),
}

impl Item {
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Thought { .. } | Self::ToolCall(_) | Self::Continuation(_) => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub items: Vec<Item>,
}

impl Step {
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.items.iter().filter_map(|item| match item {
            Item::ToolCall(call) => Some(call),
            Item::Text(_) | Item::Thought { .. } | Item::Continuation(_) => None,
        })
    }
}

/// Durable statistics reported by the provider. The completed tool-call count
/// is not stored here; it is always derived from `Turn.steps`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnStats {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub generation_ms: u64,
}

impl TurnStats {
    #[must_use]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            generation_ms: self.generation_ms.saturating_add(other.generation_ms),
        }
    }
}

/// Totals of settled turns and model usage, including compacted history.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStats {
    pub turns: u64,
    pub usage: TurnStats,
    pub completed_tool_calls: u64,
}

impl SessionStats {
    pub const ZERO: Self = Self {
        turns: 0,
        usage: TurnStats {
            input_tokens: 0,
            output_tokens: 0,
            generation_ms: 0,
        },
        completed_tool_calls: 0,
    };

    #[must_use]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            turns: self.turns.saturating_add(other.turns),
            usage: self.usage.saturating_add(other.usage),
            completed_tool_calls: self
                .completed_tool_calls
                .saturating_add(other.completed_tool_calls),
        }
    }
}

impl From<&Turn> for SessionStats {
    fn from(turn: &Turn) -> Self {
        Self {
            turns: 1,
            usage: turn.stats,
            completed_tool_calls: turn.completed_tool_calls(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
    Interrupted,
    Truncated,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub id: TurnId,
    pub input: crate::SessionInput,
    pub steps: Vec<Arc<Step>>,
    pub result: TurnResult,
    pub stats: TurnStats,
}

impl Turn {
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.steps.iter().flat_map(|step| &step.items)
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.steps.iter().flat_map(|step| step.tool_calls())
    }

    /// Completed tool-call count derived from `steps`.
    #[must_use]
    pub fn completed_tool_calls(&self) -> u64 {
        self.tool_calls().count() as u64
    }

    #[must_use]
    pub fn has_tools(&self) -> bool {
        self.tool_calls().next().is_some()
    }

    #[must_use]
    pub fn visible_text(&self) -> Option<String> {
        let text = self
            .items()
            .filter_map(Item::text)
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then_some(text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Checkpoint {
    summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conversation {
    turns: Vec<Arc<Turn>>,
    checkpoint: Option<Checkpoint>,
    archived_stats: SessionStats,
    stats: SessionStats,
    // Each event occurred before the turn at its index, or after the last turn.
    usage_events: Vec<(usize, TurnStats)>,
}

impl Conversation {
    #[must_use]
    pub const fn new() -> Self {
        Self::with_archived_stats(SessionStats::ZERO)
    }

    /// Initialize a replay or fork with the aggregate preceding its loaded turns.
    #[must_use]
    pub const fn with_archived_stats(stats: SessionStats) -> Self {
        Self {
            turns: Vec::new(),
            checkpoint: None,
            archived_stats: stats,
            stats,
            usage_events: Vec::new(),
        }
    }

    #[must_use]
    pub const fn stats(&self) -> SessionStats {
        self.stats
    }

    #[must_use]
    pub const fn archived_stats(&self) -> SessionStats {
        self.archived_stats
    }

    #[must_use]
    pub fn usage_events(&self) -> &[(usize, TurnStats)] {
        &self.usage_events
    }

    #[must_use]
    pub fn turns(&self) -> &[Arc<Turn>] {
        &self.turns
    }

    #[must_use]
    pub fn summary(&self) -> Option<&str> {
        self.checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.summary.as_str())
    }

    #[must_use]
    pub fn context(&self) -> ModelContext {
        ModelContext {
            summary: self.summary().map(str::to_string),
            turns: self.turns.to_vec(),
            current: None,
        }
    }

    #[must_use]
    pub fn context_with_summary(&self, summary: &str) -> ModelContext {
        ModelContext {
            summary: Some(summary.to_string()),
            turns: Vec::new(),
            current: None,
        }
    }

    pub fn push(&mut self, turn: Arc<Turn>, summary: Option<String>) {
        if let Some(summary) = summary {
            self.compact(summary);
        }
        self.stats = self.stats.saturating_add(SessionStats::from(turn.as_ref()));
        self.turns.push(turn);
    }

    pub fn record_usage(&mut self, usage: TurnStats) {
        self.stats.usage = self.stats.usage.saturating_add(usage);
        self.usage_events.push((self.turns.len(), usage));
    }

    pub fn compact(&mut self, summary: String) {
        self.archived_stats = self.stats();
        self.turns = Vec::new();
        self.usage_events.clear();
        self.checkpoint = Some(Checkpoint { summary });
    }

    #[must_use]
    pub fn compact_prompt(&self) -> Option<String> {
        if self.turns.is_empty() {
            return None;
        }

        let mut prompt = String::new();
        if let Some(checkpoint) = &self.checkpoint {
            prompt.push_str("[Previous summary]\n");
            prompt.push_str(checkpoint.summary.trim());
            prompt.push_str("\n\n");
        }
        for turn in &self.turns {
            prompt.push_str("[Input]\n");
            prompt.push_str(&turn.input.display_text());
            prompt.push('\n');
            for step in &turn.steps {
                for item in &step.items {
                    match item {
                        Item::Text(text) => {
                            prompt.push_str("[Assistant]\n");
                            prompt.push_str(text);
                            prompt.push('\n');
                        }
                        Item::Thought { text, .. } => {
                            prompt.push_str("[Thought]\n");
                            prompt.push_str(text);
                            prompt.push('\n');
                        }
                        Item::Continuation(_) => {}
                        Item::ToolCall(call) => {
                            prompt.push_str("[Tool call: ");
                            prompt.push_str(&call.name);
                            prompt.push_str("]\nArguments: ");
                            prompt.push_str(&call.arguments.to_string());
                            prompt.push_str("\nResult: ");
                            match &call.result {
                                Ok(output) => {
                                    push_compact_tool_output(&mut prompt, &output.text);
                                    for message in &output.messages {
                                        prompt.push_str("\n[Received message]\n");
                                        prompt.push_str(&message.display_text());
                                    }
                                }
                                Err(error) => push_compact_tool_output(&mut prompt, error),
                            }
                            prompt.push('\n');
                        }
                    }
                }
            }
            prompt.push('\n');
        }
        (!prompt.trim().is_empty()).then_some(prompt)
    }

    #[must_use]
    pub fn before(&self, turn_id: TurnId) -> Option<(Self, Input)> {
        let index = self.turns.iter().position(|turn| turn.id == turn_id)?;
        let mut prefix = Self::with_archived_stats(self.archived_stats);
        prefix.checkpoint = self.checkpoint.clone();
        let mut usage_events = self.usage_events.iter().peekable();
        for position in 0..=index {
            while let Some(&(at, usage)) = usage_events.peek().copied() {
                if at != position {
                    break;
                }
                prefix.record_usage(usage);
                usage_events.next();
            }
            if let Some(turn) = self.turns.get(position).filter(|_| position < index) {
                prefix.push(Arc::clone(turn), None);
            }
        }
        Some((prefix, self.turns[index].input.input()))
    }
}

fn push_compact_tool_output(prompt: &mut String, output: &str) {
    let total_chars = output.chars().count();
    if total_chars <= MAX_COMPACT_TOOL_OUTPUT_CHARS {
        prompt.push_str(output);
        return;
    }

    let head_chars = MAX_COMPACT_TOOL_OUTPUT_CHARS
        .saturating_sub(COMPACT_TOOL_OUTPUT_TAIL_CHARS)
        .saturating_sub(COMPACT_TOOL_OUTPUT_TRUNCATED.chars().count());
    let head_end = output
        .char_indices()
        .nth(head_chars)
        .map_or(output.len(), |(byte, _)| byte);
    let tail_start = output
        .char_indices()
        .nth(total_chars - COMPACT_TOOL_OUTPUT_TAIL_CHARS)
        .map_or(0, |(byte, _)| byte);

    prompt.push_str(&output[..head_end]);
    prompt.push_str(COMPACT_TOOL_OUTPUT_TRUNCATED);
    prompt.push_str(&output[tail_start..]);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelContext {
    summary: Option<String>,
    turns: Vec<Arc<Turn>>,
    current: Option<(Arc<Input>, Vec<Arc<Step>>)>,
}

impl ModelContext {
    /// Replace completed history while retaining the current turn overlay.
    #[must_use]
    pub fn with_summary(mut self, summary: String) -> Self {
        self.summary = Some(summary);
        self.turns.clear();
        self
    }

    #[must_use]
    pub fn with_current(mut self, input: impl Into<Arc<Input>>, steps: Vec<Arc<Step>>) -> Self {
        self.current = Some((input.into(), steps));
        self
    }

    #[must_use]
    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    #[must_use]
    pub fn turns(&self) -> &[Arc<Turn>] {
        &self.turns
    }

    #[must_use]
    pub fn current(&self) -> Option<(&Input, &[Arc<Step>])> {
        self.current
            .as_ref()
            .map(|(input, steps)| (input.as_ref(), steps.as_slice()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: u128, input: &str) -> Arc<Turn> {
        Arc::new(Turn {
            id: TurnId::from_u128(id),
            input: Input::user(input).into(),
            steps: Vec::new(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats::default(),
        })
    }

    #[test]
    fn cloning_a_model_context_shares_current_input_and_committed_steps() {
        let input = Arc::new(Input::user("question"));
        let step = Arc::new(Step {
            items: vec![Item::Text("answer".into())],
        });
        let context =
            ModelContext::default().with_current(Arc::clone(&input), vec![Arc::clone(&step)]);
        let cloned = context.clone();
        let (cloned_input, cloned_steps) = cloned.current.as_ref().unwrap();
        assert!(Arc::ptr_eq(&input, cloned_input));
        assert!(Arc::ptr_eq(&step, &cloned_steps[0]));
    }

    #[test]
    fn cached_totals_preserve_compaction_and_fork_prefixes_after_saturation() {
        let archived = SessionStats {
            turns: 2,
            usage: TurnStats {
                input_tokens: u64::MAX - 10,
                output_tokens: 20,
                generation_ms: 30,
            },
            completed_tool_calls: 3,
        };
        let mut conversation = Conversation::with_archived_stats(archived);
        conversation.compact("archived history".into());
        let mut first = turn(1, "first");
        Arc::make_mut(&mut first).stats.input_tokens = 5;
        conversation.push(first, None);
        let before_overflow = conversation.stats();
        let mut second = turn(2, "second");
        Arc::make_mut(&mut second).stats.input_tokens = 20;
        conversation.push(second, None);
        assert_eq!(conversation.stats().usage.input_tokens, u64::MAX);
        let (mut fork, _) = conversation.before(TurnId::from_u128(2)).unwrap();
        assert_eq!(fork.stats(), before_overflow);
        assert_eq!(fork.archived_stats(), archived);
        fork.compact("prefix summary".into());
        assert_eq!(fork.stats(), before_overflow);
        assert_eq!(fork.archived_stats(), before_overflow);
        assert!(fork.turns().is_empty());
        fork.push(turn(3, "next"), Some("automatic summary".into()));
        assert_eq!(fork.stats().turns, before_overflow.turns + 1);
        assert_eq!(fork.stats().usage, before_overflow.usage);
        assert_eq!(conversation.stats().turns, 4);
    }

    #[test]
    fn before_preserves_the_checkpoint_and_loaded_prefix() {
        let first = turn(1, "first");
        let second = turn(2, "second");
        let third = turn(3, "third");
        let fourth = turn(4, "fourth");
        let mut conversation = Conversation::new();
        conversation.push(first, None);
        conversation.push(second, None);
        conversation.compact("summary".to_string());
        conversation.push(Arc::clone(&third), None);
        conversation.push(Arc::clone(&fourth), None);

        let (prefix, input) = conversation.before(fourth.id).unwrap();

        assert_eq!(prefix.turns(), &[third]);
        assert_eq!(prefix.summary(), Some("summary"));
        assert_eq!(input, fourth.input.input());
    }

    #[test]
    fn fork_includes_only_usage_before_its_turn() {
        let first = turn(1, "first");
        let second = turn(2, "second");
        let mut conversation = Conversation::new();
        conversation.push(Arc::clone(&first), None);
        conversation.record_usage(TurnStats {
            input_tokens: 10,
            ..TurnStats::default()
        });
        conversation.push(Arc::clone(&second), None);
        conversation.record_usage(TurnStats {
            input_tokens: 20,
            ..TurnStats::default()
        });

        assert_eq!(conversation.stats().usage.input_tokens, 30);
        assert_eq!(
            conversation
                .before(first.id)
                .unwrap()
                .0
                .stats()
                .usage
                .input_tokens,
            0
        );
        let prefix = conversation.before(second.id).unwrap().0;
        assert_eq!(prefix.stats().usage.input_tokens, 10);
        assert_eq!(
            prefix.usage_events(),
            &[(
                1,
                TurnStats {
                    input_tokens: 10,
                    ..TurnStats::default()
                }
            )]
        );
    }

    #[test]
    fn context_only_contains_turns_after_the_checkpoint() {
        let first = turn(1, "first");
        let second = turn(2, "second");
        let mut conversation = Conversation::new();
        conversation.push(first, None);
        conversation.compact("summary".to_string());
        conversation.push(Arc::clone(&second), None);

        let context = conversation.context();

        assert_eq!(conversation.turns(), &[Arc::clone(&second)]);
        assert_eq!(context.summary(), Some("summary"));
        assert_eq!(context.turns(), &[second]);
    }

    #[test]
    fn compaction_keeps_received_message_sources_when_tool_text_is_truncated() {
        use crate::{AgentSender, ExecutionStatus, SessionId, SessionInput};
        let sender = AgentSender {
            session_id: SessionId::new(),
            name: "same name".into(),
        };
        let message = SessionInput::Agent {
            sender: sender.clone(),
            input: "original agent content".into(),
        };
        let notification = SessionInput::System {
            agent: sender.clone(),
            status: ExecutionStatus::Failed,
            diagnostic: "runtime diagnostic".into(),
        };
        let mut conversation = Conversation::new();
        conversation.push(
            Arc::new(Turn {
                id: TurnId::new(),
                input: message.clone(),
                steps: vec![Arc::new(Step {
                    items: vec![Item::ToolCall(ToolCall {
                        id: ToolCallId::new(),
                        name: "wait_agent".into(),
                        arguments: serde_json::json!({}),
                        result: Ok(ToolOutput {
                            text: "large tool header".repeat(MAX_COMPACT_TOOL_OUTPUT_CHARS),
                            messages: vec![message, notification],
                            ..Default::default()
                        }),
                    })],
                })],
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: Default::default(),
            }),
            None,
        );
        let prompt = conversation.compact_prompt().unwrap();
        assert!(!prompt.contains("[User]"));
        assert!(prompt.contains(COMPACT_TOOL_OUTPUT_TRUNCATED));
        assert!(prompt.contains(&format!("Agent same name [{}]", sender.session_id)));
        assert!(prompt.contains(&format!(
            "System notification for same name [{}]",
            sender.session_id
        )));
        assert!(prompt.contains("original agent content") && prompt.contains("runtime diagnostic"));
        assert_eq!(prompt.matches("[Received message]").count(), 2);
    }

    #[test]
    fn compact_prompt_limits_tool_text_and_omits_attachments() {
        let output = format!(
            "HEAD_START{}MIDDLE_START{}{}TAIL_END",
            "h".repeat(MAX_COMPACT_TOOL_OUTPUT_CHARS),
            "m".repeat(MAX_COMPACT_TOOL_OUTPUT_CHARS),
            "t".repeat(MAX_COMPACT_TOOL_OUTPUT_CHARS)
        );
        let mut compacted = String::new();
        push_compact_tool_output(&mut compacted, &output);
        assert!(compacted.chars().count() <= MAX_COMPACT_TOOL_OUTPUT_CHARS);
        assert!(compacted.contains("HEAD_START"));
        assert!(compacted.contains("TAIL_END"));
        assert!(!compacted.contains("MIDDLE_START"));

        let mut conversation = Conversation::new();
        conversation.push(
            Arc::new(Turn {
                id: TurnId::from_u128(1),
                input: Input::user("run").into(),
                steps: vec![Arc::new(Step {
                    items: vec![Item::ToolCall(ToolCall {
                        id: ToolCallId::from_provider("call"),
                        name: "read".to_string(),
                        arguments: serde_json::json!({}),
                        result: Ok(ToolOutput::with_attachments(
                            output,
                            vec![Content::Image {
                                media_type: "image/png".to_string(),
                                data: vec![1, 2, 3].into(),
                            }],
                        )),
                    })],
                })],
                result: TurnResult::Stopped(StopReason::EndTurn),
                stats: TurnStats::default(),
            }),
            None,
        );

        let prompt = conversation.compact_prompt().unwrap();

        assert!(prompt.contains(COMPACT_TOOL_OUTPUT_TRUNCATED));
        assert!(!prompt.contains("image/png"));
        assert!(prompt.contains("HEAD_START"));
        assert!(prompt.contains("TAIL_END"));
        assert!(!prompt.contains("MIDDLE_START"));
    }
}
