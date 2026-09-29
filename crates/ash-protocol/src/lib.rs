mod anthropic;
mod completions;
mod model_config;
mod pending_calls;
mod responses;
mod sse;

use std::{borrow::Cow, sync::Arc};

use ash_core::{Content, Input, ModelContext, Step};
use base64::Engine;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use strum::{AsRefStr, Display, EnumString};

/// Provider protocols supported by the adapters.
///
/// Variant names match the adapter modules; the serialized forms (`anthropic`,
/// `openai`, `openai-responses`) are the stable configuration values.
/// Both serde and `strum::EnumString` accept exactly those serialized forms, so
/// `Protocol` round-trips through JSON, YAML, and string parsing with the same vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, AsRefStr, Display, EnumString)]
pub enum Protocol {
    /// Anthropic Messages API.
    #[serde(rename = "anthropic")]
    #[strum(serialize = "anthropic")]
    AnthropicMessages,
    /// `OpenAI` Chat Completions API.
    #[serde(rename = "openai")]
    #[strum(serialize = "openai")]
    Completions,
    /// `OpenAI` Responses API.
    #[serde(rename = "openai-responses")]
    #[strum(serialize = "openai-responses")]
    Responses,
}

impl Protocol {
    /// Stable name used in configuration and display.
    #[must_use]
    pub fn as_config_name(&self) -> &str {
        self.as_ref()
    }
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub protocol: Protocol,
    pub api_key: secrecy::SecretString,
    pub base_url: Option<String>,
    pub model_config: ModelConfig,
}

pub use model_config::ModelConfig;

impl ProviderConfig {
    pub(crate) fn base_url<'a>(&'a self, default: &'a str) -> &'a str {
        self.base_url
            .as_deref()
            .unwrap_or(default)
            .trim_end_matches('/')
    }
}

pub(crate) fn base64_image(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub(crate) fn image_data_url(media_type: &str, data: &[u8]) -> String {
    format!("data:{media_type};base64,{}", base64_image(data))
}

pub(crate) fn join_text_contents(contents: &[Content]) -> String {
    contents
        .iter()
        .filter_map(|content| match content {
            Content::Text(text) => Some(text.as_str()),
            Content::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Build a provider content value for a user-shaped message body. `text_type`
/// is the provider's plain-text item name and `image_block` renders each image
/// item, because the three adapters differ in both names and shape.
pub(crate) fn content_value(
    contents: &[Content],
    text_type: &str,
    image_block: impl Fn(&str, &[u8]) -> Value,
) -> Value {
    if !contents
        .iter()
        .any(|content| matches!(content, Content::Image { .. }))
    {
        return json!(join_text_contents(contents));
    }

    json!(contents
        .iter()
        .map(|content| match content {
            Content::Text(text) => json!({"type": text_type, "text": text}),
            Content::Image { media_type, data } => image_block(media_type, data),
        })
        .collect::<Vec<_>>())
}

pub(crate) fn text_tool_result(output: &str, is_error: bool) -> Cow<'_, str> {
    if is_error {
        format!("Error: {output}").into()
    } else {
        output.into()
    }
}

/// Provider-neutral model client and stream vocabulary, re-exported for adapter code.
pub use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream};

#[must_use]
pub fn create_adapter(cfg: ProviderConfig) -> Arc<dyn ModelClient> {
    Arc::new(HttpAdapter {
        config: cfg,
        client: reqwest::Client::new(),
    })
}

struct HttpAdapter {
    config: ProviderConfig,
    client: reqwest::Client,
}

impl HttpAdapter {
    fn request(&self, mut body: Value) -> Result<reqwest::RequestBuilder, ash_core::ProtocolError> {
        self.config.model_config.apply(&mut body)?;
        let (default, path) = match self.config.protocol {
            Protocol::AnthropicMessages => ("https://api.anthropic.com", "/v1/messages"),
            Protocol::Completions => ("https://api.openai.com", "/v1/chat/completions"),
            Protocol::Responses => ("https://api.openai.com", "/v1/responses"),
        };
        let request = self
            .client
            .post(format!("{}{path}", self.config.base_url(default)));
        let key = self.config.api_key.expose_secret();
        let request = match self.config.protocol {
            Protocol::AnthropicMessages => request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01"),
            Protocol::Completions | Protocol::Responses => request.bearer_auth(key),
        };
        Ok(request.json(&body))
    }
}

impl ModelClient for HttpAdapter {
    fn stream(&self, req: ModelRequest) -> Result<ModelStream, ash_core::ProtocolError> {
        Ok(match self.config.protocol {
            Protocol::AnthropicMessages => sse::stream(
                self.request(anthropic::build_request(&req)?)?,
                anthropic::AnthropicDecoder::default(),
            ),
            Protocol::Completions => sse::stream(
                self.request(completions::build_request(&req)?)?,
                completions::CompletionsDecoder::default(),
            ),
            Protocol::Responses => sse::stream(
                self.request(responses::build_request(&req)?)?,
                responses::ResponsesDecoder::default(),
            ),
        })
    }
}

pub(crate) fn context_turns(
    context: &ModelContext,
) -> impl Iterator<Item = (&Input, &[Arc<Step>])> {
    context
        .turns()
        .iter()
        .map(|turn| (&turn.input, turn.steps.as_slice()))
        .chain(context.current())
}

#[cfg(test)]
pub(crate) mod test_support {
    use ash_core::{
        Content, Input, Item, ModelContext, ModelId, ModelRequest, Step, ToolCall, ToolCallId,
        ToolOutput,
    };

    pub fn request(items: Vec<Item>) -> ModelRequest {
        ModelRequest {
            model: ModelId::new("test"),
            session_id: None,
            system: None,
            context: ModelContext::default()
                .with_current(Input::user("question"), vec![Step { items }.into()]),
            tools: Vec::new(),
            max_tokens: None,
        }
    }

    pub fn tool_result(id: &str, result: Result<ToolOutput, String>) -> Item {
        Item::ToolCall(ToolCall {
            id: ToolCallId::from_provider(id),
            name: "tool".to_string(),
            arguments: serde_json::json!({}),
            result,
        })
    }

    pub fn output(text: &str, attachments: Vec<Content>) -> ToolOutput {
        ToolOutput {
            text: text.to_string(),
            attachments,
            ..ToolOutput::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::Content;

    #[test]
    fn protocol_display_uses_the_stable_configuration_names() {
        assert_eq!(Protocol::AnthropicMessages.to_string(), "anthropic");
        assert_eq!(Protocol::Completions.to_string(), "openai");
        assert_eq!(Protocol::Responses.to_string(), "openai-responses");
        // Display and `as_config_name` must stay in lockstep.
        for protocol in [
            Protocol::AnthropicMessages,
            Protocol::Completions,
            Protocol::Responses,
        ] {
            assert_eq!(protocol.to_string(), protocol.as_config_name());
        }
    }

    #[test]
    fn protocol_serde_and_configuration_names_share_one_vocabulary() {
        // serde, `EnumString`, and `as_config_name` must all accept the same
        // configuration values so JSON round-trips and string parsing never diverge.
        for protocol in [
            Protocol::AnthropicMessages,
            Protocol::Completions,
            Protocol::Responses,
        ] {
            let json = serde_json::to_value(&protocol).unwrap();
            let round_tripped: Protocol = serde_json::from_value(json).unwrap();
            assert_eq!(round_tripped, protocol);
            let parsed: Protocol = protocol.as_config_name().parse().unwrap();
            assert_eq!(parsed, protocol);
        }
    }

    #[test]
    fn provider_base_url_uses_default_and_trims_trailing_slashes() {
        let default = ProviderConfig {
            protocol: Protocol::Completions,
            api_key: secrecy::SecretString::new("key".into()),
            base_url: None,
            model_config: ModelConfig::default(),
        };
        assert_eq!(
            default.base_url("https://api.openai.com"),
            "https://api.openai.com"
        );

        let configured = ProviderConfig {
            protocol: Protocol::Completions,
            api_key: secrecy::SecretString::new("key".into()),
            base_url: Some("https://example.com/v1/".to_string()),
            model_config: ModelConfig::default(),
        };
        assert_eq!(
            configured.base_url("https://api.openai.com"),
            "https://example.com/v1"
        );
    }

    #[test]
    fn image_helpers_share_one_base64_encoding() {
        assert_eq!(
            image_data_url("image/png", b"\x00\x01\x02"),
            "data:image/png;base64,AAEC"
        );
        assert_eq!(join_text_contents(&[Content::Text("one".into())]), "one");
        assert_eq!(
            join_text_contents(&[
                Content::Text("one".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1],
                },
                Content::Text("two".into()),
            ]),
            "one\ntwo"
        );
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;

    #[test]
    fn provider_requests_preserve_urls_auth_and_body_overrides() {
        for (protocol, host, path) in [
            (
                Protocol::AnthropicMessages,
                "https://api.anthropic.com",
                "/v1/messages",
            ),
            (
                Protocol::Completions,
                "https://api.openai.com",
                "/v1/chat/completions",
            ),
            (
                Protocol::Responses,
                "https://api.openai.com",
                "/v1/responses",
            ),
        ] {
            for base_url in [None, Some("https://proxy.example/custom/".to_string())] {
                let expected_host = base_url
                    .as_deref()
                    .map(|value| value.trim_end_matches('/'))
                    .unwrap_or(host)
                    .to_string();
                let adapter = HttpAdapter {
                    config: ProviderConfig {
                        protocol: protocol.clone(),
                        api_key: secrecy::SecretString::from("test-key"),
                        base_url,
                        model_config: ModelConfig::from_options(serde_json::Map::from_iter([(
                            String::from("temperature"),
                            json!(0.25),
                        )]))
                        .unwrap(),
                    },
                    client: reqwest::Client::new(),
                };
                let request = adapter
                    .request(json!({"stream":true}))
                    .unwrap()
                    .build()
                    .unwrap();
                assert_eq!(request.url().as_str(), format!("{expected_host}{path}"));
                assert_eq!(request.method(), reqwest::Method::POST);
                if protocol == Protocol::AnthropicMessages {
                    assert_eq!(request.headers()["x-api-key"], "test-key");
                    assert_eq!(request.headers()["anthropic-version"], "2023-06-01");
                    assert!(!request.headers().contains_key("authorization"));
                } else {
                    assert_eq!(request.headers()["authorization"], "Bearer test-key");
                    assert!(!request.headers().contains_key("x-api-key"));
                }
                assert_eq!(
                    serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap())
                        .unwrap(),
                    json!({"stream":true,"temperature":0.25})
                );
            }
        }
    }
}
