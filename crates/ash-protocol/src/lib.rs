mod anthropic;
#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod compaction_cache_tests;
mod completions;
mod error;
mod estimate;
mod model_config;
mod pending_calls;
mod responses;
mod sse;
mod tool_schema;
mod usage;

use std::sync::Arc;

use ash_core::{Content, Input, ModelContext, ModelItem};
use base64::Engine;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use strum::{Display, EnumString};

/// Provider protocols supported by the adapters.
///
/// Variant names match the adapter modules; the serialized forms (`anthropic`,
/// `openai`, `openai-responses`) are the stable configuration values.
/// Both serde and `strum::EnumString` accept exactly those serialized forms, so
/// `Protocol` round-trips through JSON, YAML, and string parsing with the same vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Display, EnumString)]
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

/// Anthropic Messages API version sent with every Anthropic request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

impl Protocol {
    /// Default provider host before an explicit `base_url`.
    #[must_use]
    pub const fn default_base_url(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "https://api.anthropic.com",
            Self::Completions | Self::Responses => "https://api.openai.com",
        }
    }

    /// Tag stored on continuation payloads.
    ///
    /// This is not the configuration name: Responses stores `responses`, while
    /// configuration and `Display` use `openai-responses`.
    #[must_use]
    pub const fn continuation_protocol(self) -> &'static str {
        match self {
            Self::AnthropicMessages => anthropic::CONTINUATION_PROTOCOL,
            Self::Completions => "openai",
            Self::Responses => responses::CONTINUATION_PROTOCOL,
        }
    }

    pub fn apply_auth(
        self,
        request: reqwest::RequestBuilder,
        key: &str,
    ) -> reqwest::RequestBuilder {
        match self {
            Self::AnthropicMessages => request
                .header("x-api-key", key)
                .header("anthropic-version", ANTHROPIC_VERSION),
            Self::Completions | Self::Responses => request.bearer_auth(key),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub protocol: Protocol,
    pub api_key: secrecy::SecretString,
    pub base_url: Option<String>,
    /// Optional complete request URL. When set, it replaces the protocol default path.
    pub endpoint: Option<String>,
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

/// Validate a configured HTTP(S) endpoint before it reaches the request client.
///
/// Credentials in URLs are rejected so API keys remain in the configured auth
/// mechanism rather than being exposed through request logging or errors.
pub fn validate_http_endpoint(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|error| error.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("URL scheme must be http or https".into());
    }
    if url.host_str().is_none() {
        return Err("URL must include a host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not include credentials".into());
    }
    if url.fragment().is_some() {
        return Err("URL must not include a fragment".into());
    }
    Ok(())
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

/// Provider-neutral model client and stream vocabulary.
pub use ash_core::{
    ModelClient, ModelEvent, ModelRequest, ModelRequestRef, ModelStream, PreparedModelRequest,
};

/// Honor the system proxy for external providers, but keep local model traffic on this host.
pub fn provider_client(url: &reqwest::Url) -> reqwest::ClientBuilder {
    let client = reqwest::Client::builder();
    if is_loopback(url) {
        client.no_proxy()
    } else {
        client
    }
}

fn is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

pub fn create_adapter(
    cfg: ProviderConfig,
) -> Result<Arc<dyn ModelClient>, ash_core::ProtocolError> {
    let endpoint = cfg
        .endpoint
        .as_deref()
        .unwrap_or_else(|| cfg.base_url(cfg.protocol.default_base_url()));
    let url = reqwest::Url::parse(endpoint)
        .map_err(|e| ash_core::ProtocolError::InvalidRequest(e.to_string()))?;
    let client = provider_client(&url)
        .build()
        .map_err(|e| ash_core::ProtocolError::InvalidRequest(e.to_string()))?;
    Ok(Arc::new(HttpAdapter {
        config: cfg,
        client,
    }))
}

struct HttpAdapter {
    config: ProviderConfig,
    client: reqwest::Client,
}

impl HttpAdapter {
    fn body(&self, req: ModelRequestRef<'_>) -> Map<String, Value> {
        let mut body = match self.config.protocol {
            Protocol::AnthropicMessages => anthropic::build_request(req),
            Protocol::Completions => completions::build_request(req),
            Protocol::Responses => responses::build_request(req),
        };
        self.config
            .model_config
            .apply_request(self.config.protocol, req.max_tokens, &mut body);
        body
    }

    fn request(
        &self,
        req: ModelRequestRef<'_>,
    ) -> Result<
        (
            reqwest::RequestBuilder,
            ash_core::RequestEstimate,
            String,
            ash_core::PromptPrefix,
        ),
        ash_core::ProtocolError,
    > {
        let shape = self.body(req);
        let output_reserve = self
            .config
            .model_config
            .prepared_output_reserve(self.config.protocol, &shape);
        let options = shape
            .iter()
            .filter(|(key, _)| {
                !matches!(
                    key.as_str(),
                    "messages" | "input" | "system" | "instructions" | "tools"
                )
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let body = serde_json::to_vec(&shape)
            .map_err(|error| ash_core::ProtocolError::InvalidRequest(error.to_string()))?;
        let path = match self.config.protocol {
            Protocol::AnthropicMessages => "/v1/messages",
            Protocol::Completions => "/v1/chat/completions",
            Protocol::Responses => "/v1/responses",
        };
        let url = self
            .config
            .endpoint
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{}{path}",
                    self.config
                        .base_url(self.config.protocol.default_base_url())
                )
            });
        let budget_key = format!("{}:{url}:{}", self.config.protocol, Value::Object(options));
        let prefix = estimate::prompt_prefix(&shape, budget_key.clone());
        let estimate = ash_core::RequestEstimate {
            input_tokens: prefix.input_tokens(),
            output_reserve,
            payload_bytes: Some(body.len()),
            version: ash_core::REQUEST_ESTIMATE_VERSION,
        };
        let request = self
            .config
            .protocol
            .apply_auth(self.client.post(url), self.config.api_key.expose_secret());
        Ok((
            request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body),
            estimate,
            budget_key,
            prefix,
        ))
    }
}

impl ModelClient for HttpAdapter {
    fn output_reserve(&self) -> Option<u32> {
        self.config
            .model_config
            .output_reserve(self.config.protocol)
    }

    fn prepare(
        &self,
        req: ModelRequest,
    ) -> Result<PreparedModelRequest<'_>, ash_core::ProtocolError> {
        let (request, estimate, budget_key, prefix) =
            self.request(req.view()).map_err(error::normalize_error)?;
        let protocol = self.config.protocol;
        let model = req.model;
        Ok(PreparedModelRequest::with_estimate(estimate, move || {
            let request = request.try_clone().ok_or_else(|| {
                ash_core::ProtocolError::InvalidRequest(
                    "prepared request body cannot be replayed".into(),
                )
            })?;
            Ok(match protocol {
                Protocol::AnthropicMessages => sse::stream(
                    request,
                    anthropic::AnthropicDecoder::default().with_model(model.as_str()),
                ),
                Protocol::Completions => {
                    sse::stream(request, completions::CompletionsDecoder::default())
                }
                Protocol::Responses => sse::stream(
                    request,
                    responses::ResponsesDecoder::default().with_model(model.as_str()),
                ),
            })
        })
        .with_budget_key(budget_key)
        .with_prompt_prefix(prefix))
    }

    fn stream(&self, req: ModelRequest) -> Result<ModelStream, ash_core::ProtocolError> {
        self.prepare(req)?.stream()
    }
}

pub(crate) fn context_messages(
    context: &ModelContext,
) -> impl Iterator<Item = (&Input, &[Arc<ModelItem>])> {
    context
        .history()
        .iter()
        .map(|(input, items)| (input.as_ref(), items.as_slice()))
        .chain(context.current())
}

/// Text-only tool results move multimodal attachments and messages into a following
/// user block, preserving their order and envelopes without duplicating their text.
fn split_tool_output(call: &ash_core::ToolCall) -> (String, Vec<Content>) {
    let output = match &call.result {
        Ok(output) => output,
        Err(error) => return (format!("Error: {error}"), Vec::new()),
    };
    let id = &call.id;
    let projection = output.model_input();
    if !projection
        .content
        .iter()
        .any(|content| matches!(content, Content::Image { .. }))
    {
        return (projection.into_text(), Vec::new());
    }
    // The tool result keeps output.text; the remaining content stays beside its images.
    let content = std::iter::once(Content::Text(format!(
        "Attachments and received messages for tool call {id}:"
    )))
    .chain(projection.content.into_iter().skip(1))
    .collect();
    (output.text.clone(), content)
}

#[cfg(test)]
pub(crate) mod test_support {
    use ash_core::{
        Content, Input, ModelContext, ModelId, ModelItem, ModelRequest, ToolCall, ToolCallId,
        ToolOutput,
    };
    use std::sync::Arc;

    pub async fn read_request_body(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;

        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            headers.push(socket.read_u8().await.unwrap());
        }
        let length = String::from_utf8_lossy(&headers)
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        body
    }

    pub fn request(items: Vec<ModelItem>) -> ModelRequest {
        ModelRequest {
            model: ModelId::new("test"),
            session_id: None,
            system: None,
            context: ModelContext::default().with_current(
                Input::user("question"),
                items.into_iter().map(Arc::new).collect(),
            ),
            tools: Vec::new(),
            max_tokens: None,
        }
    }

    pub fn tool_result(id: &str, result: Result<ToolOutput, String>) -> ModelItem {
        ModelItem::ToolCall(ToolCall {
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
    fn only_loopback_providers_bypass_the_system_proxy() {
        let local =
            |host| is_loopback(&reqwest::Url::parse(&format!("http://{host}:8080/v1")).unwrap());
        assert!(local("LOCALHOST"));
        assert!(local("127.0.0.2"));
        assert!(local("[::1]"));
        assert!(!local("localhost.example.org"));
        assert!(!local("192.168.1.2"));
    }

    #[test]
    fn every_protocol_projects_context_in_order_and_keeps_full_tool_schema() {
        use ash_core::{ContextUpdate, InstructionFile, ToolDefinition};
        let rule = |body: &str| {
            ash_core::ContextRecord::new(ContextUpdate::Instructions {
                files: vec![InstructionFile {
                    path: "AGENTS.md".into(),
                    body: body.into(),
                }],
            })
        };
        let mut request = test_support::request(Vec::new());
        let baseline = vec![ContextUpdate::McpCatalog {
            servers: vec![ash_core::McpServerListing {
                name: "BASELINE_CATALOG".into(),
                description: "service".into(),
                instructions: String::new(),
                tools: vec![],
            }],
        }
        .into()];
        let system = ash_core::render_system(&baseline);
        request.context = request
            .context
            .with_summary("SUMMARY".into())
            .with_baseline(baseline, system.clone());
        request.system = Some(system);
        request
            .context
            .append_current(
                [
                    ModelItem::Text("BEFORE_UPDATE".into()),
                    ModelItem::Context(rule("NEW_RULE")),
                    ModelItem::Text("AFTER_UPDATE".into()),
                ]
                .into_iter()
                .map(Arc::new),
            )
            .unwrap();
        let schema = json!({"type":"object","required":["items"],"properties":{"items":{"type":"array","items":{"type":"object","required":["path"],"properties":{"path":{"type":"string","enum":["a","b"]}}}}}});
        request.tools = vec![ToolDefinition {
            name: "mcp__server__tool".into(),
            description: "full schema".into(),
            output_schema: Some(json!({"type": "string", "title": "SCRIPT_ONLY_RESULT"})),
            parameters_schema: schema.clone(),
        }];
        for (body, tool_schema) in [
            {
                let body = completions::build_request(request.view());
                let schema = body["tools"][0]["function"]["parameters"].clone();
                (body, schema)
            },
            {
                let body = anthropic::build_request(request.view());
                let schema = body["tools"][0]["input_schema"].clone();
                (body, schema)
            },
            {
                let body = responses::build_request(request.view());
                let schema = body["tools"][0]["parameters"].clone();
                (body, schema)
            },
        ] {
            assert_eq!(tool_schema, schema);
            assert!(!body["tools"].to_string().contains("SCRIPT_ONLY_RESULT"));
            let system = body
                .get("system")
                .or_else(|| body.get("instructions"))
                .unwrap_or_else(|| &body["messages"][0]["content"]);
            assert_eq!(system.as_str(), request.system.as_deref());
            assert!(system.as_str().unwrap().contains("BASELINE_CATALOG"));
            let messages = body
                .get("messages")
                .unwrap_or_else(|| &body["input"])
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] != "system")
                .collect::<Vec<_>>();
            let serialized = serde_json::to_string(&messages).unwrap();
            assert!(!serialized.contains("BASELINE_CATALOG"));
            let positions = [
                "SUMMARY",
                "question",
                "BEFORE_UPDATE",
                "NEW_RULE",
                "AFTER_UPDATE",
            ]
            .map(|marker| serialized.find(marker).unwrap());
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "{serialized}"
            );
        }
    }

    #[test]
    fn every_protocol_adapts_canonical_tool_schema_without_mutating_shared_definitions() {
        let definition = ash_core::ToolDefinition {
            name: "mcp__server__tool".into(),
            description: "canonical tool schema".into(),
            output_schema: None,
            parameters_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "title": "CanonicalArguments",
                "type": "object",
                "properties": {
                    "optional": {
                        "title": "Optional directory",
                        "description": "Directory to inspect",
                        "type": ["string", "null"]
                    },
                    "required_nullable": {
                        "title": "Required nullable limit",
                        "type": ["integer", "null"]
                    }
                },
                "required": ["required_nullable"],
                "additionalProperties": false
            }),
        };
        let expected = json!({
            "type": "object",
            "properties": {
                "optional": {
                    "description": "Directory to inspect",
                    "type": ["string", "null"]
                },
                "required_nullable": {"type": ["integer", "null"]}
            },
            "required": ["required_nullable"],
            "additionalProperties": false
        });
        let mut request = test_support::request(Vec::new());
        request.tools.push(definition.clone());
        for (protocol, body, schema_path) in [
            (
                "completions",
                completions::build_request(request.view()),
                "/tools/0/function/parameters",
            ),
            (
                "anthropic",
                anthropic::build_request(request.view()),
                "/tools/0/input_schema",
            ),
            (
                "responses",
                responses::build_request(request.view()),
                "/tools/0/parameters",
            ),
        ] {
            assert_eq!(
                Value::Object(body).pointer(schema_path),
                Some(&expected),
                "{protocol}"
            );
            assert_eq!(
                request.tools.as_slice(),
                std::slice::from_ref(&definition),
                "{protocol}"
            );
        }
    }

    #[test]
    fn every_protocol_preserves_optional_nullable_parameters_generated_by_define_tool() {
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct Args {
            limit: Option<u32>,
        }

        let tool = ash_core::define_tool(
            "optional_limit",
            "Inspect an optional limit",
            |_, args: Args| async move {
                Ok(args
                    .limit
                    .map_or_else(|| "none".into(), |limit| limit.to_string()))
            },
        )
        .unwrap();
        let definition = tool.definition();
        let schema = &definition.parameters_schema;
        assert_eq!(
            schema["properties"]["limit"]["type"],
            json!(["integer", "null"])
        );
        assert!(schema.get("required").is_none());

        let mut expected = schema.clone();
        expected.as_object_mut().unwrap().remove("title");
        let mut request = test_support::request(Vec::new());
        request.tools.push(definition.clone());
        for (protocol, body, schema_path) in [
            (
                "completions",
                completions::build_request(request.view()),
                "/tools/0/function/parameters",
            ),
            (
                "anthropic",
                anthropic::build_request(request.view()),
                "/tools/0/input_schema",
            ),
            (
                "responses",
                responses::build_request(request.view()),
                "/tools/0/parameters",
            ),
        ] {
            assert_eq!(
                Value::Object(body).pointer(schema_path),
                Some(&expected),
                "{protocol}"
            );
        }
        assert_eq!(request.tools, vec![definition]);
    }

    #[test]
    fn every_protocol_appends_updates_without_changing_the_existing_message_prefix() {
        use ash_core::{ContextUpdate, InstructionFile};
        let rule = |body: &str| {
            ash_core::ContextRecord::new(ContextUpdate::Instructions {
                files: vec![InstructionFile {
                    path: "AGENTS.md".into(),
                    body: body.into(),
                }],
            })
        };
        let mut request = test_support::request(Vec::new());
        let baseline = vec![rule("initial")];
        let system = ash_core::render_system(&baseline);
        request.context = request.context.with_baseline(baseline, system.clone());
        request.system = Some(system);
        request
            .context
            .append_current([Arc::new(ModelItem::Text("answer".into()))])
            .unwrap();
        let project = |request: &ModelRequest| {
            [
                completions::build_request(request.view())["messages"].clone(),
                anthropic::build_request(request.view())["messages"].clone(),
                responses::build_request(request.view())["input"].clone(),
            ]
        };
        let before = project(&request);
        let mut changed = rule("typed metadata must not be rendered again");
        changed.model_text =
            "<context_update kind=\"instructions\">\nFROZEN_UPDATE\n</context_update>".into();
        request
            .context
            .append_current([Arc::new(ModelItem::Context(changed))])
            .unwrap();
        for (before, after) in before.into_iter().zip(project(&request)) {
            let before = before.as_array().unwrap();
            let after = after.as_array().unwrap();
            assert_eq!(before, &after[..before.len()]);
            let update = after.last().unwrap();
            assert_eq!(update["role"], "user");
            let encoded = update.to_string();
            assert!(encoded.contains("<context_update kind="));
            assert!(encoded.contains("FROZEN_UPDATE"));
            assert!(!encoded.contains("typed metadata must not be rendered again"));
        }
    }

    #[test]
    fn completed_responses_keep_their_encoded_prefix_when_another_response_arrives() {
        let mut request = test_support::request(vec![
            ModelItem::Thought {
                text: "first thought".into(),
                elapsed_seconds: 1,
            },
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "anthropic".into(),
                model: "test".into(),
                data: json!({"type": "thinking", "thinking": "first thought", "signature": "signed"}),
            }),
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "responses".into(),
                model: "test".into(),
                data: json!({"type": "reasoning", "id": "first", "encrypted_content": "signed"}),
            }),
            ModelItem::Text("first answer".into()),
            ModelItem::ResponseEnd,
        ]);
        let project = |request: &ModelRequest| {
            [
                completions::build_request(request.view())["messages"].clone(),
                anthropic::build_request(request.view())["messages"].clone(),
                responses::build_request(request.view())["input"].clone(),
            ]
        };
        let before = project(&request);
        request
            .context
            .append_current(
                [
                    ModelItem::Thought {
                        text: "second thought".into(),
                        elapsed_seconds: 1,
                    },
                    ModelItem::Text("second answer".into()),
                    ModelItem::ResponseEnd,
                ]
                .into_iter()
                .map(Arc::new),
            )
            .unwrap();
        for (before, after) in before.into_iter().zip(project(&request)) {
            let before = before.as_array().unwrap();
            let after = after.as_array().unwrap();
            assert_eq!(after.len(), before.len() + 1);
            assert_eq!(before, &after[..before.len()]);
            assert!(after.last().unwrap().to_string().contains("second answer"));
        }
    }

    #[test]
    fn invalidating_continuations_does_not_merge_completed_responses() {
        let mut request = test_support::request(vec![
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "anthropic".into(),
                model: "test".into(),
                data: json!({"type": "thinking", "thinking": "private", "signature": "signed"}),
            }),
            ModelItem::Text("first answer".into()),
            ModelItem::ResponseEnd,
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "responses".into(),
                model: "test".into(),
                data: json!({"type": "reasoning", "id": "private", "encrypted_content": "signed"}),
            }),
            ModelItem::Text("second answer".into()),
            ModelItem::ResponseEnd,
        ]);
        request.context.invalidate_continuations();
        for messages in [
            completions::build_request(request.view())["messages"].clone(),
            anthropic::build_request(request.view())["messages"].clone(),
            responses::build_request(request.view())["input"].clone(),
        ] {
            let messages = messages.as_array().unwrap();
            assert_eq!(messages.len(), 3);
            assert!(messages[1].to_string().contains("first answer"));
            assert!(!messages[1].to_string().contains("second answer"));
            assert!(messages[2].to_string().contains("second answer"));
            assert!(!messages
                .iter()
                .any(|message| message.to_string().contains("signed")));
        }
    }

    #[test]
    fn response_markers_do_not_encode_empty_assistant_messages() {
        let request = test_support::request(vec![
            ModelItem::ResponseEnd,
            ModelItem::ContinuationReset,
            ModelItem::Text("answer".into()),
            ModelItem::ResponseEnd,
            ModelItem::ContinuationReset,
        ]);
        for messages in [
            completions::build_request(request.view())["messages"].clone(),
            anthropic::build_request(request.view())["messages"].clone(),
            responses::build_request(request.view())["input"].clone(),
        ] {
            let messages = messages.as_array().unwrap();
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[1]["role"], "assistant");
            assert!(messages[1].to_string().contains("answer"));
        }
    }

    #[test]
    fn continuation_identity_is_the_tag_adapters_store() {
        assert_eq!(
            Protocol::Responses.continuation_protocol(),
            responses::CONTINUATION_PROTOCOL
        );
        assert_eq!(Protocol::Responses.continuation_protocol(), "responses");
        assert_ne!(
            Protocol::Responses.to_string(),
            Protocol::Responses.continuation_protocol()
        );
        assert_eq!(
            Protocol::AnthropicMessages.continuation_protocol(),
            anthropic::CONTINUATION_PROTOCOL
        );
        assert_eq!(
            Protocol::AnthropicMessages.continuation_protocol(),
            "anthropic"
        );
        assert_eq!(Protocol::Completions.continuation_protocol(), "openai");
        assert_eq!(
            Protocol::AnthropicMessages.default_base_url(),
            "https://api.anthropic.com"
        );
        assert_eq!(
            Protocol::Responses.default_base_url(),
            "https://api.openai.com"
        );
    }

    #[test]
    fn adjacent_tools_are_serialized_as_ordered_call_result_pairs() {
        use test_support::{request, tool_result};
        let request = request(vec![
            tool_result("call-a", Ok("result alpha".into())),
            tool_result("call-b", Err("error beta".into())),
        ]);
        let chat = completions::build_request(request.view());
        assert_eq!(chat["messages"].as_array().unwrap().len(), 5);
        for (call, result, id) in [(1, 2, "call-a"), (3, 4, "call-b")] {
            assert_eq!(chat["messages"][call]["tool_calls"][0]["id"], id);
            assert_eq!(chat["messages"][result]["tool_call_id"], id);
            assert_eq!(
                chat["messages"][call]["tool_calls"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        let anthropic = anthropic::build_request(request.view());
        assert_eq!(anthropic["messages"].as_array().unwrap().len(), 5);
        for (call, result, id) in [(1, 2, "call-a"), (3, 4, "call-b")] {
            assert_eq!(anthropic["messages"][call]["content"][0]["id"], id);
            assert_eq!(
                anthropic["messages"][result]["content"][0]["tool_use_id"],
                id
            );
            assert_eq!(
                anthropic["messages"][call]["content"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
        }
        let responses = responses::build_request(request.view());
        assert_eq!(responses["input"].as_array().unwrap().len(), 5);
        for (call, result, id) in [(1, 2, "call-a"), (3, 4, "call-b")] {
            assert_eq!(responses["input"][call]["type"], "function_call");
            assert_eq!(responses["input"][result]["type"], "function_call_output");
            assert_eq!(responses["input"][call]["call_id"], id);
            assert_eq!(responses["input"][result]["call_id"], id);
        }
    }

    #[test]
    fn text_between_tools_stays_after_the_first_result_and_before_the_next_call() {
        use ash_core::ModelItem;
        use test_support::{request, tool_result};
        let request = request(vec![
            ModelItem::Text("text before".into()),
            tool_result("call-a", Ok("result alpha".into())),
            ModelItem::Text("text between".into()),
            tool_result("call-b", Ok("result beta".into())),
            ModelItem::Text("text after".into()),
        ]);
        for body in [
            completions::build_request(request.view()),
            anthropic::build_request(request.view()),
            responses::build_request(request.view()),
        ] {
            let wire = serde_json::to_string(&body).unwrap();
            let ordered = [
                "text before",
                "result alpha",
                "text between",
                "result beta",
                "text after",
            ]
            .map(|text| wire.find(text).unwrap());
            assert!(ordered.windows(2).all(|pair| pair[0] < pair[1]), "{wire}");
        }
    }

    #[test]
    fn tool_images_stay_with_each_result_before_the_next_call() {
        use test_support::{output, request, tool_result};
        let image = |data: &[u8]| Content::Image {
            media_type: "image/png".into(),
            data: data.into(),
        };
        let request = request(vec![
            tool_result("call-alpha", Ok(output("result alpha", vec![image(b"ab")]))),
            tool_result("call-beta", Ok(output("result beta", vec![image(b"cd")]))),
        ]);
        for body in [
            completions::build_request(request.view()),
            anthropic::build_request(request.view()),
            responses::build_request(request.view()),
        ] {
            let wire = serde_json::to_string(&body).unwrap();
            let ordered =
                ["call-alpha", "YWI=", "call-beta", "Y2Q="].map(|text| wire.find(text).unwrap());
            assert!(ordered.windows(2).all(|pair| pair[0] < pair[1]), "{wire}");
            for text in ["result alpha", "result beta", "YWI=", "Y2Q="] {
                assert_eq!(wire.matches(text).count(), 1, "{wire}");
            }
        }
    }

    #[test]
    fn received_model_inputs_keep_user_role_and_content_order_on_replay() {
        // Adapters consume projected inputs; source wrapping is not a provider concern.
        let report = Input {
            content: vec![
                Content::Text("<agent_message>report before image".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                },
                Content::Text("report after image</agent_message>".into()),
            ],
        };
        let live = test_support::request(vec![
            test_support::tool_result("wait-call", Ok("wait status".into())),
            ModelItem::Input(Arc::new(report)),
            ModelItem::Input(Arc::new(Input::user("second supplement"))),
            ModelItem::Text("answer after reports".into()),
        ]);
        let mut replay = live.clone();
        replay.context = replay.context.finish_current();
        for (builder, key) in [
            (
                completions::build_request
                    as fn(ash_core::ModelRequestRef<'_>) -> Map<String, Value>,
                "messages",
            ),
            (anthropic::build_request, "messages"),
            (responses::build_request, "input"),
        ] {
            let body = builder(live.view());
            assert_eq!(builder(replay.view()), body);
            let wire = serde_json::to_string(&body).unwrap();
            let tokens = [
                "wait status",
                "<agent_message>report before image",
                "AQID",
                "report after image</agent_message>",
                "second supplement",
                "answer after reports",
            ];
            for token in tokens {
                assert_eq!(wire.matches(token).count(), 1, "{token}: {wire}");
            }
            let positions = tokens.map(|token| wire.find(token).unwrap());
            assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{wire}");
            for text in ["<agent_message>report before image", "second supplement"] {
                let entry = body[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| entry.to_string().contains(text))
                    .unwrap();
                assert_eq!(entry["role"], "user");
            }
        }
    }

    #[test]
    fn protocol_display_uses_the_stable_configuration_names() {
        assert_eq!(Protocol::AnthropicMessages.to_string(), "anthropic");
        assert_eq!(Protocol::Completions.to_string(), "openai");
        assert_eq!(Protocol::Responses.to_string(), "openai-responses");
    }

    #[test]
    fn protocol_serde_and_configuration_names_share_one_vocabulary() {
        for protocol in [
            Protocol::AnthropicMessages,
            Protocol::Completions,
            Protocol::Responses,
        ] {
            let json = serde_json::to_value(protocol).unwrap();
            assert_eq!(json.as_str(), Some(protocol.to_string().as_str()));
            let round_tripped: Protocol = serde_json::from_value(json).unwrap();
            assert_eq!(round_tripped, protocol);
            let parsed: Protocol = protocol.to_string().parse().unwrap();
            assert_eq!(parsed, protocol);
        }
    }

    #[test]
    fn provider_base_url_uses_default_and_trims_trailing_slashes() {
        let default = ProviderConfig {
            protocol: Protocol::Completions,
            api_key: secrecy::SecretString::new("key".into()),
            base_url: None,
            endpoint: None,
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
            endpoint: None,
            model_config: ModelConfig::default(),
        };
        assert_eq!(
            configured.base_url("https://api.openai.com"),
            "https://example.com/v1"
        );
    }

    #[test]
    fn validates_http_endpoints_without_allowing_embedded_credentials() {
        for value in [
            "https://example.test",
            "http://127.0.0.1:8080/v1",
            "https://example.test/custom/chat/completions?version=1",
        ] {
            assert!(validate_http_endpoint(value).is_ok(), "{value}");
        }
        for value in [
            "example.test",
            "ftp://example.test",
            "https://",
            "https://user:pass@example.test",
            "https://example.test/#fragment",
        ] {
            assert!(validate_http_endpoint(value).is_err(), "{value}");
        }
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
                    data: vec![1].into(),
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
    use ash_core::ModelItem;

    fn adapter(protocol: Protocol) -> HttpAdapter {
        HttpAdapter {
            config: ProviderConfig {
                protocol,
                api_key: secrecy::SecretString::from("test-key"),
                base_url: None,
                endpoint: None,
                model_config: ModelConfig::default(),
            },
            client: reqwest::Client::new(),
        }
    }

    #[tokio::test]
    async fn prepared_http_request_estimates_and_replays_the_same_serialized_body() {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut bodies = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                bodies.push(test_support::read_request_body(&mut socket).await);
                let body = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            bodies
        });
        let mut config = adapter(Protocol::Completions).config;
        config.base_url = Some(format!("http://{address}"));
        let adapter = create_adapter(config).unwrap();
        let request = test_support::request(vec![ash_core::ModelItem::Text("你好".into())]);
        let prepared = adapter.prepare(request).unwrap();
        for _ in 0..2 {
            let mut stream = prepared.stream().unwrap();
            assert!(matches!(
                stream.next().await.unwrap().unwrap(),
                ModelEvent::Stop(ash_core::StopReason::EndTurn)
            ));
        }
        let bodies = server.await.unwrap();
        assert_eq!(bodies[0], bodies[1]);
        assert_eq!(
            prepared.estimated_tokens(),
            estimate::estimate_request_shape(
                &serde_json::from_slice::<Map<String, Value>>(&bodies[0]).unwrap()
            )
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&bodies[0]).unwrap()["model"],
            "test"
        );
    }

    #[test]
    fn estimates_signed_reasoning_once_and_ignores_incompatible_payloads() {
        for (protocol, name) in [
            (Protocol::AnthropicMessages, "anthropic"),
            (Protocol::Responses, "responses"),
        ] {
            let adapter = adapter(protocol);
            let continuation = ash_core::Continuation {
                tools_hash: None,
                protocol: name.into(),
                model: "test".into(),
                data: json!({"type": "reasoning", "thinking": "x".repeat(8192)}),
            };
            let items = vec![
                ModelItem::Continuation(continuation.clone()),
                ModelItem::Text("answer".into()),
            ];
            let request = test_support::request(items.clone());
            let mut displayed = items;
            displayed.insert(
                0,
                ModelItem::Thought {
                    text: "x".repeat(8192),
                    elapsed_seconds: 1,
                },
            );
            assert_eq!(
                adapter.prepare(request).unwrap().estimated_tokens(),
                adapter
                    .prepare(test_support::request(displayed))
                    .unwrap()
                    .estimated_tokens(),
            );

            let text_only = test_support::request(vec![ModelItem::Text("answer".into())]);
            for incompatible in [
                ash_core::Continuation {
                    tools_hash: None,
                    model: "other".into(),
                    ..continuation.clone()
                },
                ash_core::Continuation {
                    tools_hash: None,
                    protocol: "other".into(),
                    ..continuation.clone()
                },
            ] {
                let request = test_support::request(vec![
                    ModelItem::Continuation(incompatible),
                    ModelItem::Text("answer".into()),
                ]);
                assert_eq!(
                    adapter.prepare(request).unwrap().estimated_tokens(),
                    adapter
                        .prepare(text_only.clone())
                        .unwrap()
                        .estimated_tokens(),
                );
            }
        }
    }

    #[test]
    fn completions_estimate_counts_thoughts_and_ignores_opaque_continuations() {
        let adapter = adapter(Protocol::Completions);
        let plain = test_support::request(vec![ModelItem::Text("answer".into())]);
        let items = vec![
            ModelItem::Thought {
                text: "x".repeat(8192),
                elapsed_seconds: 1,
            },
            ModelItem::Text("answer".into()),
        ];
        let request = test_support::request(items.clone());
        assert!(
            adapter.prepare(request.clone()).unwrap().estimated_tokens()
                > adapter.prepare(plain).unwrap().estimated_tokens()
        );
        let mut with_payload = items;
        with_payload.insert(
            0,
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "anthropic".into(),
                model: "test".into(),
                data: json!({"thinking": "x".repeat(8192)}),
            }),
        );
        assert_eq!(
            adapter.prepare(request).unwrap().estimated_tokens(),
            adapter
                .prepare(test_support::request(with_payload))
                .unwrap()
                .estimated_tokens(),
        );
    }

    #[test]
    fn complete_endpoint_overrides_provider_base_url_and_protocol_path() {
        for protocol in [
            Protocol::AnthropicMessages,
            Protocol::Completions,
            Protocol::Responses,
        ] {
            let mut adapter = adapter(protocol);
            adapter.config.base_url = Some("https://provider.example".into());
            adapter.config.endpoint = Some("https://gateway.example/custom?version=1".into());
            let request = adapter
                .request(test_support::request(Vec::new()).view())
                .unwrap()
                .0
                .build()
                .unwrap();
            assert_eq!(
                request.url().as_str(),
                "https://gateway.example/custom?version=1"
            );
            if protocol == Protocol::AnthropicMessages {
                assert_eq!(request.headers()["x-api-key"], "test-key");
            } else {
                assert_eq!(request.headers()["authorization"], "Bearer test-key");
            }
        }
    }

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
                        protocol,
                        api_key: secrecy::SecretString::from("test-key"),
                        base_url,
                        endpoint: None,
                        model_config: ModelConfig::from_options(serde_json::Map::from_iter([(
                            String::from("temperature"),
                            json!(0.25),
                        )]))
                        .unwrap(),
                    },
                    client: reqwest::Client::new(),
                };
                let request = adapter
                    .request(test_support::request(Vec::new()).view())
                    .unwrap()
                    .0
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
                let body =
                    serde_json::from_slice::<Value>(request.body().unwrap().as_bytes().unwrap())
                        .unwrap();
                assert_eq!(body["stream"], true);
                assert_eq!(body["temperature"], 0.25);
                assert_eq!(body["model"], "test");
            }
        }
    }
}
