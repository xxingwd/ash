mod app;
mod config;
mod models;
mod persistence;
mod project;
mod settings;
mod state;

pub use app::App;
pub use ash_agent::{ForkedSession, Session, SessionObservation, Submission};
pub use config::AppConfig;
pub use models::{
    Config as ModelConfiguration, Model as ModelDefinition, ModelCatalog, ModelOption,
    ModelSelection, Models, Provider as ProviderDefinition,
};
pub use project::{canonical_working_dir, workspace_session_directory, Project};
pub use settings::{ExtensionConfiguration, McpExtension};

/// Model selection succeeded even when saving application preferences failed.
pub struct ModelChange {
    pub selected: ModelSelection,
    pub warning: Option<String>,
}
