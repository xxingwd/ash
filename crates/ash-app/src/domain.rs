use ash_agent::AgentConfig;
use ash_core::{BranchId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub directory: PathBuf,
    pub name: Option<String>,
    pub archived: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub parent_id: Option<SessionId>,
    pub root_id: SessionId,
    pub selected_branch_id: BranchId,
    pub name: String,
    pub title: Option<String>,
    pub config: AgentConfig,
    pub archived: bool,
    pub revision: u64,
    pub origin: Option<Origin>,
    pub created_at: String,
    /// Maximum creation or Followup/Steer submission time; never moves backwards.
    /// Reads, metadata edits, Inject submissions and execution completion do not change it.
    pub updated_at: String,
}
/// Provenance only: a copy owns all its records independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub session_id: SessionId,
}
/// A root session and the revision captured when the batch was selected.
#[derive(Debug, Clone, Copy)]
pub struct SessionArchiveTarget {
    pub session_id: SessionId,
    pub expected_revision: u64,
}

#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageContentView {
    Text {
        text: String,
        truncated: bool,
    },
    Image {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        content_index: u64,
        media_type: String,
        alt: Option<String>,
    },
}
#[derive(Debug, Clone)]
pub struct Attachment {
    pub media_type: String,
    pub data: Arc<[u8]>,
}
