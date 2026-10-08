use std::pin::Pin;

use derive_more::{Display, From, Into};
use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::{ModelContext, ProtocolError, SessionId, StopReason, ToolCallId, ToolDefinition};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, From, Into, Display)]
pub struct ModelId(String);

impl ModelId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone)]
pub struct ModelRequest {
    pub model: ModelId,
    /// Stable session identity available to adapters for prompt caching.
    pub session_id: Option<SessionId>,
    pub system: Option<String>,
    pub context: ModelContext,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: Option<u32>,
}

/// Borrowed request fields used for inspection and model routing.
#[derive(Clone, Copy)]
pub struct ModelRequestRef<'a> {
    pub model: &'a ModelId,
    pub session_id: Option<SessionId>,
    pub system: Option<&'a str>,
    pub context: &'a ModelContext,
    pub tools: &'a [ToolDefinition],
    pub max_tokens: Option<u32>,
}

impl ModelRequest {
    #[must_use]
    pub fn view(&self) -> ModelRequestRef<'_> {
        ModelRequestRef {
            model: &self.model,
            session_id: self.session_id,
            system: self.system.as_deref(),
            context: &self.context,
            tools: &self.tools,
            max_tokens: self.max_tokens,
        }
    }
}

/// A translated request that can start a fresh stream for each retry.
/// The implementation owns any wire payload; core never interprets it.
pub struct PreparedModelRequest<'a> {
    estimated_tokens: Option<usize>,
    start: Box<dyn Fn() -> Result<ModelStream, ProtocolError> + Send + 'a>,
}

impl<'a> PreparedModelRequest<'a> {
    pub fn new(
        estimated_tokens: Option<usize>,
        start: impl Fn() -> Result<ModelStream, ProtocolError> + Send + 'a,
    ) -> Self {
        Self {
            estimated_tokens,
            start: Box::new(start),
        }
    }

    #[must_use]
    pub const fn estimated_tokens(&self) -> Option<usize> {
        self.estimated_tokens
    }

    pub fn stream(&self) -> Result<ModelStream, ProtocolError> {
        (self.start)()
    }
}

/// Provider-neutral streaming event. Incremental by nature; only a terminal
/// `Stop` is a reliable boundary across reconnects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEvent {
    Text(String),
    Reasoning(String),
    Continuation(crate::Continuation),
    ToolCall {
        id: ToolCallId,
        name: String,
        /// Raw JSON, parsed at the tool execution boundary.
        arguments: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    Stop(StopReason),
}

pub type ModelStream =
    Pin<Box<dyn Stream<Item = Result<ModelEvent, ProtocolError>> + Send + 'static>>;

/// Provider-neutral streaming model interface used by the agent runtime.
pub trait ModelClient: Send + Sync {
    /// Estimate the outbound request after protocol translation, when available.
    /// Clients without a protocol-specific estimate use the runtime's fallback.
    fn estimate_request_tokens(&self, _request: ModelRequestRef<'_>) -> Option<usize> {
        None
    }

    /// Translate once before budget checks, retaining the payload for retries.
    /// Custom clients may keep the default estimator and streaming behavior.
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let estimated_tokens = self.estimate_request_tokens(request.view());
        Ok(PreparedModelRequest::new(estimated_tokens, move || {
            self.stream(request.clone())
        }))
    }

    /// Start a model stream for the given request.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolError`] when the request cannot be started (invalid
    /// request shape, transport failure, or provider rejection).
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError>;
}
