use ash_agent::Session;
use ash_core::{SessionId, SessionIdentity};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) use ash_core::CollaborationLifecycle as Lifecycle;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tree {
    #[serde(skip)]
    pub lifecycle: Lifecycle,
    #[serde(skip)]
    pub delivery_error: Option<String>,
    pub nodes: BTreeMap<SessionId, Node>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Node {
    pub identity: SessionIdentity,
    pub name: String,
    pub profile: String,
    #[serde(skip)]
    pub session: Option<Session>,
}
