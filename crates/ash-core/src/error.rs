use std::time::Duration;
#[derive(Debug, thiserror::Error)]
pub enum AshError {
    #[error("protocol: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("tool: {0}")]
    Tool(#[from] ToolError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage: {0}")]
    Storage(String),
    #[error("config: {0}")]
    Config(String),
    #[error(transparent)]
    App(#[from] AppError),
    #[error("cancelled")]
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, serde::Serialize)]
pub enum AppError {
    #[error("busy")]
    Busy,
    #[error("identity or revision conflict")]
    Conflict,
    #[error("not found")]
    NotFound,
    #[error("forbidden")]
    Forbidden,
    #[error("capacity exhausted")]
    Overloaded,
    #[error("payload is too large")]
    PayloadTooLarge,
    #[error("public message {message_id} exceeds the read budget")]
    MessageTooLarge { message_id: crate::MessageId },
    #[error("page read cancelled")]
    ReadCancelled,
    #[error("application has shut down")]
    StorageUnavailable,
    #[error("commit outcome is unknown")]
    OutcomeUnknown,
}
#[derive(Debug, Clone, thiserror::Error)]
pub enum ProtocolError {
    #[error("auth failed: {message}")]
    Auth { message: String },
    #[error("rate limited: {message}")]
    RateLimited { message: String },
    #[error("upstream {status}: {message}")]
    Upstream { status: u16, message: String },
    #[error("request failed: {0}")]
    Request(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("invalid upstream response: {0}")]
    InvalidResponse(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("{0}")]
    Execution(String),
    #[error("command exited with {status}: {output}")]
    CommandFailed { status: String, output: String },
    #[error("timeout after {0:?}")]
    Timeout(Duration),
    #[error("deadline exceeded")]
    DeadlineExceeded,
    #[error("cancelled")]
    Cancelled,
}
