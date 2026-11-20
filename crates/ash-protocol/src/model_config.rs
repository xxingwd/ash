use ash_core::ProtocolError;
use serde_json::{Map, Value};

const RESERVED_ROOTS: &[&str] = &[
    "input",
    "instructions",
    "messages",
    "model",
    "stream",
    "stream_options",
    "system",
    "tools",
];

#[derive(Debug, Clone, Default)]
pub struct ModelConfig {
    options: Map<String, Value>,
}

impl ModelConfig {
    /// Accept native protocol options while protecting the conversation envelope.
    pub fn from_options(options: Map<String, Value>) -> Result<Self, ProtocolError> {
        if let Some(key) = options
            .keys()
            .find(|key| RESERVED_ROOTS.contains(&key.as_str()))
        {
            return Err(ProtocolError::InvalidRequest(format!(
                "model options cannot override the '{key}' request field"
            )));
        }
        Ok(Self { options })
    }

    fn output_field(&self, protocol: crate::Protocol) -> &'static str {
        match protocol {
            crate::Protocol::Responses => "max_output_tokens",
            crate::Protocol::AnthropicMessages => "max_tokens",
            crate::Protocol::Completions
                if self.options.contains_key("max_tokens")
                    && !self.options.contains_key("max_completion_tokens") =>
            {
                "max_tokens"
            }
            crate::Protocol::Completions => "max_completion_tokens",
        }
    }

    /// Resolve the ordinary route cap, before any per-request preference.
    pub(crate) fn output_reserve(&self, protocol: crate::Protocol) -> Option<u32> {
        let field = self.output_field(protocol);
        match self.options.get(field) {
            Some(value) => value.as_u64().and_then(|value| u32::try_from(value).ok()),
            None => (protocol == crate::Protocol::AnthropicMessages)
                .then_some(crate::anthropic::DEFAULT_MAX_OUTPUT_TOKENS),
        }
    }

    /// Native options remain authoritative, including explicit nulls and conflicting fields.
    /// Only adapter-generated defaults are adjusted for provider compatibility.
    pub(crate) fn apply_request(
        &self,
        protocol: crate::Protocol,
        request_max_tokens: Option<u32>,
        body: &mut Map<String, Value>,
    ) {
        if protocol == crate::Protocol::Completions && self.output_field(protocol) == "max_tokens" {
            // Legacy-only routes must not acquire an additional modern cap.
            body.remove("max_completion_tokens");
        }
        body.extend(self.options.clone());
        if protocol == crate::Protocol::AnthropicMessages
            && !self.options.contains_key("max_tokens")
        {
            let thinking = body
                .get("thinking")
                .filter(|thinking| thinking["type"] == "enabled");
            let ordinary_cap = crate::anthropic::DEFAULT_MAX_OUTPUT_TOKENS;
            if let (Some(preferred), Some(thinking)) = (
                request_max_tokens,
                thinking.and_then(|thinking| thinking["budget_tokens"].as_u64()),
            ) {
                // Keep a valid ordinary thinking configuration rather than shrinking its
                // reasoning budget or leaving only one token for the visible summary.
                if u64::from(preferred) <= thinking && thinking < u64::from(ordinary_cap) {
                    body.insert("max_tokens".into(), ordinary_cap.into());
                }
            }
        }
    }

    pub(crate) fn prepared_output_reserve(
        &self,
        protocol: crate::Protocol,
        body: &Map<String, Value>,
    ) -> Option<u32> {
        body.get(self.output_field(protocol))
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(value: Value) -> ModelConfig {
        ModelConfig::from_options(value.as_object().unwrap().clone()).unwrap()
    }

    #[test]
    fn native_options_preserve_values_and_override_request_defaults() {
        let options = json!({
            "reasoning": {"effort": "high"},
            "include": ["reasoning.encrypted_content"],
            "temperature": 0.2,
            "parallel_tool_calls": true,
            "max_tokens": 4096,
            "note": null,
        });
        let mut body = Map::from_iter([
            ("model".into(), json!("actual")),
            ("messages".into(), json!([])),
            ("max_tokens".into(), json!(8192)),
        ]);
        config(options.clone()).apply_request(crate::Protocol::AnthropicMessages, None, &mut body);
        for (key, value) in options.as_object().unwrap() {
            assert_eq!(&body[key], value);
        }
        assert_eq!(body["model"], "actual");
        assert_eq!(body["messages"], json!([]));
    }

    #[test]
    fn configurations_are_reusable_and_independent() {
        let first = config(json!({"temperature": 0.2}));
        let second = config(json!({"temperature": 0.9}));
        let mut first_body = Map::new();
        let mut second_body = Map::new();
        first.apply_request(crate::Protocol::Responses, None, &mut first_body);
        second.apply_request(crate::Protocol::Responses, None, &mut second_body);
        assert_eq!(first_body["temperature"], 0.2);
        assert_eq!(second_body["temperature"], 0.9);
        let mut repeated = Map::new();
        first.apply_request(crate::Protocol::Responses, None, &mut repeated);
        assert_eq!(first_body, repeated);
    }

    #[test]
    fn rejects_structural_request_fields() {
        for key in RESERVED_ROOTS {
            assert!(
                ModelConfig::from_options(Map::from_iter([(key.to_string(), json!(null))]))
                    .is_err()
            );
        }
    }
}
