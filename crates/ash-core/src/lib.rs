mod budget;
pub use budget::*;
mod bytes;
mod context;
pub use bytes::ByteCount;
pub use context::*;
mod message;
pub use message::*;
mod domain;
pub use domain::*;
mod conversation;
mod error;
mod estimate;
mod event;
pub use estimate::*;
mod model;
mod paths;
mod tool;
mod tool_preview;
mod turn;
mod types;
pub use turn::*;

pub use conversation::*;
pub use error::*;
pub use event::*;
pub use model::{
    ModelClient, ModelEvent, ModelId, ModelRequest, ModelRequestRef, ModelStream, ModelUsage,
    PreparedModelRequest, PromptPrefix,
};
pub use paths::*;
pub use tool::*;
pub use tool_preview::*;
pub use types::*;

/// Background tools use pipes and must not open a console when Ash has none.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}
