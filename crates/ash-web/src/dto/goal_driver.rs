//! Explicit, bounded continuation grants; Goal revisions remain decimal strings.
use serde::Serialize;
use ts_rs::TS;

#[derive(Clone, Serialize, TS)]
pub struct GoalPolicy {
    pub max_rounds: u16,
    pub max_stalled_rounds: u16,
    pub max_seconds: u32,
}
#[derive(Clone, Serialize, TS)]
pub struct GoalContinuation {
    pub session_id: String,
    pub goal_revision: String,
    pub policy: GoalPolicy,
    pub rounds_started: u16,
    pub stalled_rounds: u16,
    pub in_flight: Option<String>,
    pub status: GoalContinuationStatus,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoalContinuationStatus {
    Armed,
    Disarmed { reason: GoalDisarmReason },
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum GoalDisarmReason {
    Explicit,
    Input,
    Stop,
    Branch,
    GoalChanged,
    Inactive,
    RoundLimit,
    NoProgress,
    Deadline,
    ExecutionEnded,
}
impl From<&ash_app::GoalContinuation> for GoalContinuation {
    fn from(value: &ash_app::GoalContinuation) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            goal_revision: value.goal_revision.to_string(),
            policy: GoalPolicy {
                max_rounds: value.policy.max_rounds,
                max_stalled_rounds: value.policy.max_stalled_rounds,
                max_seconds: value.policy.max_seconds,
            },
            rounds_started: value.rounds_started,
            stalled_rounds: value.stalled_rounds,
            in_flight: value.in_flight.map(|id| id.to_string()),
            status: match &value.status {
                ash_app::GoalContinuationStatus::Armed => GoalContinuationStatus::Armed,
                ash_app::GoalContinuationStatus::Disarmed { reason } => {
                    GoalContinuationStatus::Disarmed {
                        reason: match reason {
                            ash_app::GoalDisarmReason::Explicit => GoalDisarmReason::Explicit,
                            ash_app::GoalDisarmReason::Input => GoalDisarmReason::Input,
                            ash_app::GoalDisarmReason::Stop => GoalDisarmReason::Stop,
                            ash_app::GoalDisarmReason::Branch => GoalDisarmReason::Branch,
                            ash_app::GoalDisarmReason::GoalChanged => GoalDisarmReason::GoalChanged,
                            ash_app::GoalDisarmReason::Inactive => GoalDisarmReason::Inactive,
                            ash_app::GoalDisarmReason::RoundLimit => GoalDisarmReason::RoundLimit,
                            ash_app::GoalDisarmReason::NoProgress => GoalDisarmReason::NoProgress,
                            ash_app::GoalDisarmReason::Deadline => GoalDisarmReason::Deadline,
                            ash_app::GoalDisarmReason::ExecutionEnded => {
                                GoalDisarmReason::ExecutionEnded
                            }
                        },
                    }
                }
            },
        }
    }
}
