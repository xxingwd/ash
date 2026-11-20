//! Frozen Project, Session, and Goal records used by the schema 27 conversion.

use ash_agent::AgentConfig;
use ash_core::{BranchId, ProjectId, Reference, SessionId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Project {
    pub id: ProjectId,
    pub directory: PathBuf,
    pub name: Option<String>,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Session {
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
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin {
    pub session_id: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GoalRecord<R = Reference> {
    pub session_id: SessionId,
    pub revision: u64,
    pub goal: Option<Goal<R>>,
    pub updated_by: Option<R>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Goal<R = Reference> {
    pub content: String,
    pub progress: String,
    pub state: GoalState<R>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum GoalState<R = Reference> {
    Paused,
    Active,
    Blocked { reason: String },
    Completed { claim: String, evidence: Vec<R> },
}
