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

    pub(crate) fn apply(&self, body: &mut Value) -> Result<(), ProtocolError> {
        let object = body.as_object_mut().ok_or_else(|| {
            ProtocolError::InvalidRequest("request body must be a JSON object".into())
        })?;
        object.extend(self.options.clone());
        Ok(())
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
        let mut body = json!({"model": "actual", "messages": [], "max_tokens": 8192});
        config(options.clone()).apply(&mut body).unwrap();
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
        let mut first_body = json!({});
        let mut second_body = json!({});
        first.apply(&mut first_body).unwrap();
        second.apply(&mut second_body).unwrap();
        assert_eq!(first_body["temperature"], 0.2);
        assert_eq!(second_body["temperature"], 0.9);
        let mut repeated = json!({});
        first.apply(&mut repeated).unwrap();
        assert_eq!(first_body, repeated);
    }

    #[test]
    fn rejects_structural_request_fields_and_non_object_requests() {
        for key in RESERVED_ROOTS {
            assert!(
                ModelConfig::from_options(Map::from_iter([(key.to_string(), json!(null))]))
                    .is_err()
            );
        }
        assert!(ModelConfig::default().apply(&mut json!([])).is_err());
    }
}
