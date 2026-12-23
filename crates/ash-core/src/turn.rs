//! Agent execution output, compaction cursors and input submission identity.
use crate::{
    BranchId, BudgetCheckpoint, ContextRecord, InputMode, ItemId, QueueOrder, StopReason,
    ToolCallId, ToolPreview, ToolProgress, TurnId,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TurnCursor {
    EndOfTurn { turn_id: TurnId },
    ThroughItem { turn_id: TurnId, item_id: ItemId },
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
        content: MessageContent,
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

#[cfg(test)]
mod tests {
    use super::*;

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
