//! Goal wire facts: revisions follow the RPC decimal-string convention.
use super::Reference;
use serde::Serialize;
use ts_rs::TS;

#[derive(Clone, Serialize, TS)]
pub struct GoalRecord {
    pub session_id: String,
    pub revision: String,
    pub goal: Option<Goal>,
    pub updated_by: Option<Reference>,
}

#[derive(Clone, Serialize, TS)]
pub struct Goal {
    pub content: String,
    pub progress: String,
    pub state: GoalState,
}

#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoalState {
    Paused,
    Active,
    Blocked {
        reason: String,
    },
    Completed {
        claim: String,
        evidence: Vec<Reference>,
    },
}

impl From<&ash_app::GoalRecord> for GoalRecord {
    fn from(record: &ash_app::GoalRecord) -> Self {
        Self {
            session_id: record.session_id.to_string(),
            revision: record.revision.to_string(),
            goal: record.goal.as_ref().map(|goal| Goal {
                content: goal.content.clone(),
                progress: goal.progress.clone(),
                state: match &goal.state {
                    ash_app::GoalState::Paused => GoalState::Paused,
                    ash_app::GoalState::Active => GoalState::Active,
                    ash_app::GoalState::Blocked { reason } => GoalState::Blocked {
                        reason: reason.clone(),
                    },
                    ash_app::GoalState::Completed { claim, evidence } => GoalState::Completed {
                        claim: claim.clone(),
                        evidence: evidence.iter().map(Reference::from).collect(),
                    },
                },
            }),
            updated_by: record.updated_by.as_ref().map(Reference::from),
        }
    }
}
