mod agent;
mod capabilities;
mod context;
pub mod engine;
mod extension;
mod frontmatter;
mod instructions;
mod mcp;
mod mcp_discovery;
mod profile;
mod prompt;
mod skill;

pub use agent::{Agent, AgentConfig, DEFAULT_MAX_CONTEXT_TOKENS};
pub use instructions::Instructions;
pub use mcp::{McpManager, McpServerConfig};
pub use profile::Profile;
pub use prompt::{PromptContext, BASE_INSTRUCTIONS};
pub use skill::Skill;
