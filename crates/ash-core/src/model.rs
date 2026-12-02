use std::{pin::Pin, sync::Arc};

use derive_more::{Display, From, Into};
use futures::Stream;
use serde::{Deserialize, Serialize};

use crate::{
    ModelContext, ProtocolError, RequestEstimate, SessionId, StopReason, ToolCallId, ToolDefinition,
};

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

/// Weighted, whole-wire-block prompt identity for conservative cache comparisons.
#[derive(Debug, Clone)]
pub struct PromptPrefix(Arc<PromptPrefixData>);

#[derive(Debug)]
struct PromptPrefixData {
    scope: String,
    blocks: Vec<(u64, usize)>,
    input_tokens: usize,
}

impl PromptPrefix {
    /// Blocks are (fingerprint, weighted bytes); four weighted bytes represent one token.
    pub fn new(scope: String, blocks: Vec<(u64, usize)>) -> Self {
        let bytes = blocks
            .iter()
            .map(|(_, bytes)| *bytes)
            .fold(0usize, usize::saturating_add);
        Self(Arc::new(PromptPrefixData {
            scope,
            blocks,
            input_tokens: bytes.div_ceil(4),
        }))
    }

    #[must_use]
    pub fn input_tokens(&self) -> usize {
        self.0.input_tokens
    }

    #[must_use]
    pub fn shared_tokens(&self, other: &Self) -> usize {
        if self.0.scope != other.0.scope {
            return 0;
        }
        self.0
            .blocks
            .iter()
            .zip(&other.0.blocks)
            .take_while(|(left, right)| left == right)
            .map(|(block, _)| block.1)
            .fold(0usize, usize::saturating_add)
            .div_ceil(4)
    }
}

/// A translated request that can start a fresh stream for each retry.
/// The implementation owns any wire payload; core never interprets it.
pub struct PreparedModelRequest<'a> {
    estimate: Option<RequestEstimate>,
    budget_key: Option<String>,
    prompt_prefix: Option<PromptPrefix>,
    start: Box<dyn Fn() -> Result<ModelStream, ProtocolError> + Send + 'a>,
}

impl<'a> PreparedModelRequest<'a> {
    pub fn new(
        estimated_tokens: Option<usize>,
        start: impl Fn() -> Result<ModelStream, ProtocolError> + Send + 'a,
    ) -> Self {
        Self {
            estimate: estimated_tokens.map(|input_tokens| RequestEstimate {
                input_tokens,
                output_reserve: None,
                payload_bytes: None,
                version: crate::REQUEST_ESTIMATE_VERSION,
            }),
            budget_key: None,
            prompt_prefix: None,
            start: Box::new(start),
        }
    }

    pub fn with_estimate(
        estimate: RequestEstimate,
        start: impl Fn() -> Result<ModelStream, ProtocolError> + Send + 'a,
    ) -> Self {
        Self {
            estimate: Some(estimate),
            budget_key: None,
            prompt_prefix: None,
            start: Box::new(start),
        }
    }

    /// Adapter/configuration identity, excluding the conversation itself.
    pub fn with_budget_key(mut self, key: String) -> Self {
        self.budget_key = Some(key);
        self
    }

    pub fn with_prompt_prefix(mut self, prefix: PromptPrefix) -> Self {
        self.prompt_prefix = Some(prefix);
        self
    }

    #[must_use]
    pub fn prompt_prefix(&self) -> Option<&PromptPrefix> {
        self.prompt_prefix.as_ref()
    }

    pub fn budget_key(&self) -> Option<&str> {
        self.budget_key.as_deref()
    }

    #[must_use]
    pub const fn estimate(&self) -> Option<RequestEstimate> {
        self.estimate
    }

    #[must_use]
    pub const fn estimated_tokens(&self) -> Option<usize> {
        match self.estimate {
            Some(estimate) => Some(estimate.input_tokens),
            None => None,
        }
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
    Usage(ModelUsage),
    Stop(StopReason),
}

/// Cumulative provider statistics for one actual model attempt.
/// `None` means unreported, not zero. Cache/reasoning details are subsets of
/// the input/output totals, never additional window occupancy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// The provider has reported final statistics, not a mid-stream snapshot.
    pub complete: bool,
}

impl ModelUsage {
    /// Merge a normalized cumulative snapshot, retaining fields not reported by it.
    pub fn merge(&mut self, snapshot: Self) {
        self.input_tokens = snapshot.input_tokens.or(self.input_tokens);
        self.output_tokens = snapshot.output_tokens.or(self.output_tokens);
        self.cache_read_tokens = snapshot.cache_read_tokens.or(self.cache_read_tokens);
        self.cache_creation_tokens = snapshot
            .cache_creation_tokens
            .or(self.cache_creation_tokens);
        self.reasoning_tokens = snapshot.reasoning_tokens.or(self.reasoning_tokens);
        self.complete |= snapshot.complete;
    }

    #[must_use]
    pub fn is_calibratable(&self) -> bool {
        self.complete && self.input_tokens.is_some() && self.output_tokens.is_some()
    }
}

pub type ModelStream =
    Pin<Box<dyn Stream<Item = Result<ModelEvent, ProtocolError>> + Send + 'static>>;

/// Provider-neutral streaming model interface used by the agent runtime.
pub trait ModelClient: Send + Sync {
    /// Configured route output cap for requests without a per-request override.
    /// `None` means the client/provider default is unknown.
    fn output_reserve(&self) -> Option<u32> {
        None
    }

    /// Translate once before budget checks, retaining the payload for retries.
    /// Clients without a wire payload use the shared conservative estimate.
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let estimate = RequestEstimate {
            input_tokens: crate::estimate_request_tokens(request.view()),
            output_reserve: request.max_tokens.or_else(|| self.output_reserve()),
            payload_bytes: None,
            version: crate::REQUEST_ESTIMATE_VERSION,
        };
        Ok(PreparedModelRequest::with_estimate(estimate, move || {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_snapshots_replace_reported_fields_without_inventing_missing_values() {
        let mut usage = ModelUsage::default();
        usage.merge(ModelUsage {
            input_tokens: Some(10),
            output_tokens: Some(8),
            ..ModelUsage::default()
        });
        usage.merge(ModelUsage {
            output_tokens: Some(0),
            complete: true,
            ..ModelUsage::default()
        });
        assert_eq!(
            usage,
            ModelUsage {
                input_tokens: Some(10),
                output_tokens: Some(0),
                complete: true,
                ..ModelUsage::default()
            }
        );
        assert!(usage.is_calibratable());
    }

    #[test]
    fn partial_usage_and_unknown_output_cannot_calibrate() {
        assert!(!ModelUsage {
            input_tokens: Some(10),
            output_tokens: Some(0),
            ..ModelUsage::default()
        }
        .is_calibratable());
        assert!(!ModelUsage {
            input_tokens: Some(10),
            complete: true,
            ..ModelUsage::default()
        }
        .is_calibratable());
    }

    #[test]
    fn non_http_output_reserve_is_unknown_by_default() {
        struct Client;
        impl ModelClient for Client {
            fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
                Ok(Box::pin(futures::stream::empty()))
            }
        }
        assert_eq!(Client.output_reserve(), None);
    }

    #[test]
    fn legacy_prepared_requests_keep_unknown_estimates_unknown() {
        let prepared = PreparedModelRequest::new(None, || Ok(Box::pin(futures::stream::empty())));
        assert_eq!(prepared.estimate(), None);
        assert_eq!(prepared.estimated_tokens(), None);
    }
}
