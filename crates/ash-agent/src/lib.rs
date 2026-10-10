mod agent;
mod context;
mod engine;
mod frontmatter;
mod jsonl;
mod mcp;
mod profile;
mod prompt;
pub mod repository;
mod runtime;
mod session;
mod skill;

pub use agent::{Agent, AgentConfig, DEFAULT_MAX_CONTEXT_TOKENS};
pub use ash_core::{Input, SessionEvent};
pub use mcp::{load_mcp_tools, McpManager, McpServerConfig};
pub use profile::Profile;
pub use prompt::{PromptContext, BASE_INSTRUCTIONS};
pub use runtime::Runtime;
pub(crate) use session::SessionActorState;
pub use session::{ForkedSession, Session, SessionObservation, Submission};
pub use skill::{install as install_skills, Skill};

/// Query saved root metadata without activating any Session actor.
pub async fn list_saved_sessions(
    directory: &std::path::Path,
) -> Result<Vec<ash_core::SessionSummary>, ash_core::AshError> {
    jsonl::JsonlSessionStore::new(directory).list_roots().await
}
