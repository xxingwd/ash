//! Durable Turn/Item facts. Model request projections use `ModelItem`, not these types.
//!
//! These are the App's canonical history facts. The engine's execution-local
//! Parts are projected into Items at confirmation; schema-27 Message facts are
//! confined to the offline migration boundary.
use crate::{
    BranchId, BudgetCheckpoint, ContextRecord, InputMode, ItemId, ProviderData, QueueOrder,
    SessionId, StopReason, ToolCallId, ToolPreview, ToolProgress, TurnId, Usage,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnCursor {
    EndOfTurn { turn_id: TurnId },
    ThroughItem { turn_id: TurnId, item_id: ItemId },
}

/// A live branch head is an execution identity, not a frozen end-of-turn cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnHead {
    Running { turn_id: TurnId },
    Fixed { cursor: TurnCursor },
}

/// Private continuation invalidation is not a frozen history endpoint.
/// A whole-turn boundary also invalidates future confirmations of that running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderBoundary {
    ThroughTurn { turn_id: TurnId },
    ThroughItem { turn_id: TurnId, item_id: ItemId },
}

/// Branch history and original submission identity, independent of visual grouping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnBranch {
    pub id: BranchId,
    pub session_id: SessionId,
    pub fork: Option<TurnCursor>,
    pub head: Option<TurnHead>,
    pub request: serde_json::Value,
    pub provider_floor: Option<ProviderBoundary>,
    pub next_queue: QueueOrder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TurnRef {
    pub session_id: SessionId,
    pub turn_id: TurnId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemRef {
    pub session_id: SessionId,
    pub item_id: ItemId,
    pub content_index: Option<u64>,
}

/// An inline selection, never an alias row or a second content owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reference {
    Turn {
        target: TurnRef,
    },
    Item {
        target: ItemRef,
    },
    Slice {
        session_id: SessionId,
        cursor: TurnCursor,
    },
    Selection {
        session_id: SessionId,
        items: Vec<ItemId>,
    },
    Invocation {
        target: InvocationRef,
    },
}

/// Call provenance may outlive an unconfirmed tool item; it is not confirmed evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvocationRef {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub tool_item_id: ItemId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    Conversation,
    Compaction,
}

/// A real execution result. Preserved history is a cursor, never another result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum TurnResult {
    Yielded,
    Stopped(StopReason),
    Cancelled,
    Interrupted,
    Truncated,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnState {
    Pending {
        first_item: ItemId,
    },
    Withdrawn {
        first_item: ItemId,
        at: String,
    },
    Running {
        execution: TurnKind,
        parent: Option<TurnCursor>,
        started_at: String,
        usage: Usage,
        consumed_through: Option<ItemId>,
    },
    Finished {
        execution: TurnKind,
        parent: Option<TurnCursor>,
        started_at: String,
        finished_at: String,
        result: TurnResult,
        usage: Usage,
        consumed_through: Option<ItemId>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub id: TurnId,
    pub session_id: SessionId,
    pub branch_id: BranchId,
    pub created_at: String,
    pub state: TurnState,
}

/// Immutable ingress identity. It neither grants admission nor duplicates a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub original_branch_id: BranchId,
    pub original_mode: InputMode,
    pub queue_order: QueueOrder,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageSource {
    Assistant,
    User,
    Goal {
        revision: u64,
    },
    ScheduledTask {
        schedule_id: uuid::Uuid,
        scheduled_at: i64,
    },
    Channel {
        channel_id: String,
        sender: String,
    },
    Agent {
        source: Reference,
    },
    AgentFinished {
        execution: TurnRef,
        result: TurnResult,
    },
    RequestCancelled {
        request: Reference,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MessageContent {
    Text {
        text: String,
    },
    Image {
        media_type: String,
        data: Arc<[u8]>,
        alt: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ItemSummary {
    Running {
        started_at: String,
    },
    Finished {
        text: String,
        covered: TurnCursor,
        elapsed_seconds: u64,
    },
    Failed {
        elapsed_seconds: u64,
        error: String,
    },
    Cancelled {
        elapsed_seconds: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ItemBody {
    Message {
        source: MessageSource,
        content: Vec<MessageContent>,
        submission: Option<Submission>,
        reply_to: Option<Reference>,
    },
    Reasoning {
        text: String,
        elapsed_seconds: u64,
    },
    Tool {
        call_id: ToolCallId,
        name: String,
        preview: Box<ToolPreview>,
        progress: ToolProgress,
    },
    Context {
        update: ContextRecord,
    },
    ContextBaseline {
        values: Vec<ContextRecord>,
        system: String,
    },
    Summary {
        progress: ItemSummary,
    },
    ResponseEnd {
        budget: Option<BudgetCheckpoint>,
    },
    ContinuationReset,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: ItemId,
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub position: u64,
    pub body: ItemBody,
    pub provider: Option<ProviderData>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexecuted_states_cannot_carry_execution_facts() {
        let pending = serde_json::json!({"kind":"pending", "first_item":ItemId::new()});
        assert!(serde_json::from_value::<TurnState>(pending.clone()).is_ok());
        for field in ["usage", "started_at", "result", "parent"] {
            let mut invalid = pending.clone();
            invalid[field] = serde_json::Value::Null;
            assert!(serde_json::from_value::<TurnState>(invalid).is_err());
        }
        let withdrawn = serde_json::json!({"kind":"withdrawn", "first_item":ItemId::new(), "at":"withdrawn before running"});
        assert!(serde_json::from_value::<TurnState>(withdrawn.clone()).is_ok());
        let mut invalid = withdrawn;
        invalid["usage"] = serde_json::to_value(Usage::default()).unwrap();
        assert!(serde_json::from_value::<TurnState>(invalid).is_err());
    }

    #[test]
    fn preserved_history_is_not_a_real_turn_result_or_an_item_receipt_variant() {
        assert!(
            serde_json::from_value::<TurnResult>(serde_json::json!({"kind":"preserved"})).is_err()
        );
        assert!(serde_json::from_value::<ItemBody>(
            serde_json::json!({"kind":"received", "input_ids":[ItemId::new()]})
        )
        .is_err());
        let empty_end = TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        };
        assert_eq!(
            serde_json::from_value::<TurnCursor>(serde_json::to_value(empty_end).unwrap()).unwrap(),
            empty_end
        );
    }
}
