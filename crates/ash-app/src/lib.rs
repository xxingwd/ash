mod active_parts;
mod app;
mod bots;
mod collaboration;
mod config;
mod context;
mod copy;
mod domain;
mod extensions;
mod models;
mod observation;
mod operations;
mod persistence;
mod preview;
mod project;
mod read_model;
mod runtime;
mod settings;
mod skills;
mod storage;
mod terminal;
mod tool_result;
mod waiting;

#[cfg(test)]
mod file_mutation_tests;

pub use app::App;
pub use bots::*;
pub use config::AppConfig;
pub use domain::*;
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
pub use settings::{ExtensionConfiguration, McpExtension};
pub use skills::SkillInstallation;
pub use terminal::{Terminal, TerminalAttachment};
#[cfg(test)]
mod tests;
