mod active_parts;
mod app;
mod collaboration;
mod config;
mod context;
mod copy;
mod domain;
mod extensions;
mod file_changes;
mod models;
mod observation;
mod persistence;
mod preview;
mod project;
mod read_model;
mod runtime;
mod settings;
mod skills;
mod storage;
mod tool_result;
mod waiting;

#[cfg(test)]
mod file_change_tests;

pub use app::App;
pub use config::AppConfig;
pub use domain::*;
pub use models::{
    Config as ModelConfiguration, Model as ModelDefinition, ModelList, ModelOption, Models,
    Provider as ProviderDefinition,
};
pub use observation::{Observed, Observer};
pub use preview::{StepPhase, StepPreview, StepPreviewBody};
pub use project::canonical_working_dir;
pub use read_model::*;
pub use settings::{ExtensionConfiguration, McpExtension};
pub use skills::SkillInstallation;
#[cfg(test)]
mod tests;
