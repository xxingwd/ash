use crate::OperationId;
use ash_core::{InvocationRef, ItemRef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CreationSource {
    Tool {
        invocation: InvocationRef,
    },
    Host {
        operation_id: OperationId,
        source: ItemRef,
    },
}
