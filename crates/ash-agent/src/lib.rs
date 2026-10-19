mod agent;
mod context;
pub mod engine;
mod frontmatter;
mod mcp;
mod profile;
mod prompt;
pub mod repository;
mod skill;

pub use agent::{Agent, AgentConfig, DEFAULT_MAX_CONTEXT_TOKENS};
pub use mcp::{load_mcp_tools, McpManager, McpServerConfig};
pub use profile::Profile;
pub use prompt::{PromptContext, BASE_INSTRUCTIONS};
pub use skill::{install as install_skills, Skill};
