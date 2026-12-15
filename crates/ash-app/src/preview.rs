use ash_core::ItemId;
use serde::{Deserialize, Serialize};

/// Maximum Unicode scalar values in each overview string. Full content belongs to history.
pub(crate) const PREVIEW_CHARS: usize = 160;

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepPreview {
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub id: ItemId,
    pub body: StepPreviewBody,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepPreviewBody {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Image {
        alt: Option<String>,
    },
    Tool {
        name: String,
        phase: StepPhase,
        waiting_for_agent: bool,
    },
    Summary {
        phase: StepPhase,
    },
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    Preparing,
    Running,
    Finished,
    Failed,
    Cancelled,
}
