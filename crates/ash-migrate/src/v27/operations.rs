//! Frozen operation and receipt formats used by the schema 27 conversion.

use ash_core::{Input, ItemId, ItemRef, ProjectId, SessionId, TurnRef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct OperationId(pub uuid::Uuid);

#[cfg(test)]
impl OperationId {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentProfile {
    Default,
    Explore,
    Review,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateAgent<I = ItemId> {
    pub name: String,
    pub input: Input,
    pub profile: Option<AgentProfile>,
    pub request_id: Option<I>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentTask<I = ItemId> {
    pub input: Input,
    pub request_id: Option<I>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct AgentReceipt<I = ItemId> {
    pub agent_id: SessionId,
    pub input_item_id: I,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum HostAction<I = ItemId> {
    Create(CreateAgent<I>),
    CreateInWorkspace {
        request: CreateAgent<I>,
        workspace: ProjectId,
    },
    Deliver {
        target: SessionId,
        task: AgentTask<I>,
        mode: DeliveryMode,
    },
    Interrupt {
        target: SessionId,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryMode {
    Followup,
    Inject,
}
impl From<DeliveryMode> for ash_core::InputMode {
    fn from(value: DeliveryMode) -> Self {
        match value {
            DeliveryMode::Followup => Self::Followup,
            DeliveryMode::Inject => Self::Inject,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HostOperation<S = ItemRef, I = ItemId> {
    pub id: OperationId,
    pub source: S,
    pub action: HostAction<I>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum OperationReceipt<I = ItemId, E = TurnRef> {
    Input(AgentReceipt<I>),
    Interrupted {
        target: SessionId,
        execution: Option<E>,
    },
}
