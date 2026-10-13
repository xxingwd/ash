mod app;
mod config;
mod models;
mod persistence;
mod project;
mod state;

pub use app::App;
pub use ash_agent::{ForkedSession, Session, SessionObservation, Submission};
pub use config::AppConfig;
pub use models::{ModelCatalog, ModelOption, ModelSelection, Models};
pub use project::{canonical_working_dir, workspace_session_directory, Project};

/// Model selection succeeded even when saving application preferences failed.
pub struct ModelChange {
    pub selected: ModelSelection,
    pub warning: Option<String>,
}
