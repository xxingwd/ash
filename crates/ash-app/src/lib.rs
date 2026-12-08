mod active_parts;
#[cfg(target_os = "linux")]
mod agent_terminal;
mod app;
mod bots;
mod collaboration;
mod compaction_history;
mod config;
mod domain;
mod extensions;
mod goal_driver;
mod goals;
mod harness;
mod models;
mod observation;
mod operations;
mod persistence;
mod preview;
mod project;
mod read_model;
mod runtime;
mod schedules;
mod settings;
mod skills;
mod storage;
mod terminal;
mod tool_result;
mod turn_context;
mod turn_parts;
pub use storage::transactions as turns;
mod waiting;
mod workspace;

#[cfg(test)]
mod file_mutation_tests;

pub use app::App;
pub use bots::*;
pub use config::AppConfig;
pub use domain::*;
pub use goal_driver::{GoalContinuation, GoalContinuationStatus, GoalDisarmReason, GoalPolicy};
pub use goals::{Goal, GoalAction, GoalRecord, GoalState};
pub use harness::Harness;
pub use models::{
    Config as ModelConfiguration, Model as ModelDefinition, ModelDefaults, ModelList, ModelOption,
    Models, Provider as ProviderDefinition,
};
pub use observation::{Observed, Observer};
pub use operations::{
    AgentProfile, AgentReceipt, AgentState, AgentTask, Collaboration, CreateAgent, OperationId,
    TargetState, WaitAgents, WaitReason, WaitResult,
};
pub use preview::{StepPhase, StepPreview, StepPreviewBody};
pub use project::canonical_working_dir;
pub use read_model::*;
pub use schedules::{
    BotSchedule, ScheduleAction, ScheduleConfig, ScheduleNotification, ScheduleNotificationResult,
    ScheduleRun, ScheduleRunPage, ScheduleRunResult, ScheduleRunStatus, ScheduleRunSummary,
};
pub use settings::{ExtensionConfiguration, McpExtension};
pub use skills::SkillInstallation;
pub use terminal::{Terminal, TerminalAttachment, TerminalSize};
#[cfg(test)]
mod tests;
