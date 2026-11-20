use std::collections::BTreeMap;

use ash_core::{ModelItem, ProtocolError, StopReason};
use serde_json::{json, Map, Value};
use std::sync::Arc;

use crate::{
    base64_image, context_messages, pending_calls::PendingCall, sse, usage::AnthropicUsage,
};
use ash_core::{ModelEvent, ModelRequestRef};

pub(crate) const CONTINUATION_PROTOCOL: &str = "anthropic";

pub(crate) const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8_192;

fn anthropic_image_block(media_type: &str, data: &[u8]) -> Value {
    json!({
        "type": "image",
        "source": {
            "type": "base64",
            "media_type": media_type,
            "data": base64_image(data),
        }
    })
}

pub(crate) fn build_request(req: ModelRequestRef<'_>) -> Map<String, Value> {
    let mut messages = Vec::new();
    if let Some(summary) = req.context.summary() {
        messages.push(json!({
            "role": "assistant",
            "content": [{"type": "text", "text": summary}],
        }));
    }
    for (input, items) in context_messages(req.context) {
        messages.push(json!({
            "role": "user",
            "content": anthropic_blocks(&input.content),
        }));
        push_items(&mut messages, items, req.model.as_str());
    }

    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": crate::tool_schema::parameters(&tool.parameters_schema),
            })
        })
        .collect();

    let mut body = Map::from_iter([
        ("model".into(), req.model.as_str().into()),
        ("messages".into(), Value::Array(messages)),
        ("stream".into(), true.into()),
        (
            "max_tokens".into(),
            req.max_tokens.unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS).into(),
        ),
        ("cache_control".into(), json!({"type": "ephemeral"})),
    ]);
    if let Some(system) = &req.system {
        body.insert("system".into(), json!(system));
    }
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    body
}

fn anthropic_blocks(contents: &[ash_core::Content]) -> Vec<Value> {
    contents
        .iter()
        .filter_map(|content| match content {
            // Anthropic rejects empty text blocks, including image-only tool projections.
            ash_core::Content::Text(text) if text.is_empty() => None,
            ash_core::Content::Text(text) => Some(json!({"type": "text", "text": text})),
            ash_core::Content::Image { media_type, data } => {
                Some(anthropic_image_block(media_type, data))
            }
        })
        .collect()
}

fn append_json_string(value: &mut Value, field: &str, extra: &str) {
    match value.get_mut(field) {
        Some(Value::String(current)) => current.push_str(extra),
        _ => value[field] = Value::String(extra.to_string()),
    }
}

fn push_items(messages: &mut Vec<Value>, items: &[Arc<ModelItem>], model: &str) {
    let mut assistant = Vec::new();
    for item in items {
        match item.as_ref() {
            ModelItem::Input(value) => {
                if !assistant.is_empty() {
                    messages.push(
                        json!({"role":"assistant", "content":std::mem::take(&mut assistant)}),
                    );
                }
                messages.push(json!({"role":"user", "content":anthropic_blocks(&value.content)}));
            }
            ModelItem::Context(update) => {
                if !assistant.is_empty() {
                    messages.push(
                        json!({"role":"assistant", "content":std::mem::take(&mut assistant)}),
                    );
                }
                messages.push(json!({"role":"user", "content":anthropic_blocks(&update.model_input().content)}));
            }
            ModelItem::ResponseEnd | ModelItem::ContinuationReset => {
                if !assistant.is_empty() {
                    messages.push(
                        json!({"role":"assistant", "content":std::mem::take(&mut assistant)}),
                    );
                }
            }
            ModelItem::Text(text) => assistant.push(json!({"type": "text", "text": text})),
            ModelItem::Continuation(data)
                if data.protocol == CONTINUATION_PROTOCOL && data.model == model =>
            {
                assistant.push(data.data.clone())
            }
            ModelItem::Thought { .. } | ModelItem::Continuation(_) => {}
            ModelItem::ToolCall(call) => {
                assistant.push(json!({
                    "type": "tool_use", "id": call.id.as_str(),
                    "name": call.name, "input": call.arguments,
                }));
                messages.push(json!({
                    "role": "assistant", "content": std::mem::take(&mut assistant),
                }));
                let (projection, is_error) = match &call.result {
                    Ok(output) => (output.model_input(), false),
                    Err(error) => (ash_core::Input::user(error), true),
                };
                let content = anthropic_blocks(&projection.content);
                messages.push(json!({
                    "role": "user", "content": [{
                        "type": "tool_result", "tool_use_id": call.id.as_str(),
                        "content": content, "is_error": is_error,
                    }],
                }));
            }
        }
    }
    if !assistant.is_empty() {
        messages.push(json!({"role": "assistant", "content": assistant}));
    }
}

#[derive(Default)]
pub(crate) struct AnthropicDecoder {
    model: String,
    thinking: BTreeMap<u64, Value>,
    calls: BTreeMap<u64, PendingCall>,
    /// Stop reason announced by `message_delta`; not yet a terminal state.
    announced_stop: Option<StopReason>,
    /// Stop reason confirmed by `message_stop`; drives `finalize`.
    completed_stop: Option<StopReason>,
    usage: AnthropicUsage,
}

impl AnthropicDecoder {
    pub(crate) fn with_model(mut self, model: &str) -> Self {
        self.model = model.to_string();
        self
    }
    fn block_index(event: &Value) -> Result<u64, ProtocolError> {
        event["index"].as_u64().ok_or_else(|| {
            ProtocolError::InvalidResponse(
                "Anthropic content-block event is missing index".to_string(),
            )
        })
    }
}

impl sse::Decoder for AnthropicDecoder {
    fn decode(&mut self, data: &str) -> Result<sse::DecodeResult, ProtocolError> {
        let event: Value = serde_json::from_str(data)
            .map_err(|error| ProtocolError::InvalidResponse(error.to_string()))?;
        let mut items = Vec::new();
        let event_type = event["type"].as_str().ok_or_else(|| {
            ProtocolError::InvalidResponse("Anthropic event is missing type".to_string())
        })?;
        match event_type {
            "message_start" => self.message_start(&event, &mut items),
            "content_block_start" => self.content_block_start(&event)?,
            "content_block_delta" => self.content_block_delta(&event, &mut items)?,
            "content_block_stop" => self.content_block_stop(&event, &mut items)?,
            "message_delta" => self.message_delta(&event, &mut items),
            "message_stop" => {
                self.message_stop()?;
                if let Some(usage) = self.usage.finish() {
                    items.push(ModelEvent::Usage(usage));
                }
                return Ok(sse::DecodeResult::Close(items));
            }
            "error" => return Err(Self::stream_error(&event)),
            _ => {}
        }
        Ok(sse::DecodeResult::Continue(items))
    }

    fn finalize(self) -> Result<(Vec<ModelEvent>, Option<StopReason>), ProtocolError> {
        Ok((Vec::new(), self.completed_stop))
    }
}

impl AnthropicDecoder {
    fn message_start(&mut self, event: &Value, items: &mut Vec<ModelEvent>) {
        if let Some(usage) = event["message"].get("usage") {
            items.push(ModelEvent::Usage(self.usage.update(usage)));
        }
    }

    fn content_block_start(&mut self, event: &Value) -> Result<(), ProtocolError> {
        let block = &event["content_block"];
        if matches!(
            block["type"].as_str(),
            Some("thinking" | "redacted_thinking")
        ) {
            self.thinking
                .insert(Self::block_index(event)?, block.clone());
        }
        if block["type"].as_str() == Some("tool_use") {
            let index = Self::block_index(event)?;
            let id = block["id"].as_str().ok_or_else(|| {
                ProtocolError::InvalidResponse("Anthropic tool-use block is missing id".to_string())
            })?;
            let name = block["name"].as_str().ok_or_else(|| {
                ProtocolError::InvalidResponse(
                    "Anthropic tool-use block is missing name".to_string(),
                )
            })?;
            self.calls.insert(index, PendingCall::new(id, name));
        }
        Ok(())
    }

    fn content_block_delta(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        let delta = &event["delta"];
        match delta["type"].as_str() {
            Some("text_delta") => {
                if let Some(text) = delta["text"].as_str() {
                    items.push(ModelEvent::Text(text.to_string()));
                }
            }
            Some("signature_delta") => {
                let index = Self::block_index(event)?;
                let block = self.thinking.get_mut(&index).ok_or_else(|| {
                    ProtocolError::InvalidResponse(
                        "signature references unknown thinking block".into(),
                    )
                })?;
                let signature = delta["signature"].as_str().ok_or_else(|| {
                    ProtocolError::InvalidResponse("signature delta is missing signature".into())
                })?;
                append_json_string(block, "signature", signature);
            }
            Some("thinking_delta") => {
                if let Some(text) = delta["thinking"].as_str() {
                    let index = Self::block_index(event)?;
                    let block = self.thinking.get_mut(&index).ok_or_else(|| {
                        ProtocolError::InvalidResponse(
                            "thinking delta references unknown block".into(),
                        )
                    })?;
                    append_json_string(block, "thinking", text);
                    items.push(ModelEvent::Reasoning(text.to_string()));
                }
            }
            Some("input_json_delta") => {
                let index = Self::block_index(event)?;
                let partial = delta["partial_json"].as_str().ok_or_else(|| {
                    ProtocolError::InvalidResponse(
                        "Anthropic tool-input delta is missing partial_json".to_string(),
                    )
                })?;
                let call = self.calls.get_mut(&index).ok_or_else(|| {
                    ProtocolError::InvalidResponse(format!(
                        "Anthropic tool-input delta references unknown block {index}"
                    ))
                })?;
                call.append_arguments(partial);
            }
            _ => {}
        }
        Ok(())
    }

    fn content_block_stop(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        let index = Self::block_index(event)?;
        if let Some(data) = self.thinking.remove(&index) {
            if data["type"] == "thinking" && data["signature"].as_str().is_none_or(str::is_empty) {
                // Unsigned reasoning is display-only; replaying it would invalidate history.
                tracing::warn!(
                    index,
                    "omitting Anthropic thinking block without a signature"
                );
            } else {
                items.push(ModelEvent::Continuation(ash_core::Continuation {
                    tools_hash: None,
                    protocol: CONTINUATION_PROTOCOL.into(),
                    model: self.model.clone(),
                    data,
                }));
            }
        }
        if let Some(call) = self.calls.remove(&index) {
            items.push(call.finish("Anthropic")?);
        }
        Ok(())
    }

    fn message_delta(&mut self, event: &Value, items: &mut Vec<ModelEvent>) {
        if let Some(usage) = event.get("usage") {
            items.push(ModelEvent::Usage(self.usage.update(usage)));
        }
        if let Some(reason) = event["delta"]["stop_reason"]
            .as_str()
            .filter(|reason| !reason.trim().is_empty())
        {
            self.announced_stop = Some(match reason {
                "end_turn" | "tool_use" | "stop_sequence" => StopReason::EndTurn,
                "max_tokens" => StopReason::MaxTokens,
                other => StopReason::Other(other.to_string()),
            });
        }
    }

    fn message_stop(&mut self) -> Result<(), ProtocolError> {
        if !self.calls.is_empty() || !self.thinking.is_empty() {
            return Err(ProtocolError::InvalidResponse(
                "Anthropic message stopped with an unfinished tool call".to_string(),
            ));
        }
        let stop = self.announced_stop.take().ok_or_else(|| {
            ProtocolError::InvalidResponse(
                "Anthropic message stopped without a stop reason".to_string(),
            )
        })?;
        self.completed_stop = Some(stop);
        Ok(())
    }

    fn stream_error(event: &Value) -> ProtocolError {
        let error = &event["error"];
        if let Some(error) = crate::error::provider_context_limit(error) {
            return error;
        }
        let error_type = error["type"].as_str();
        let message = error["message"]
            .as_str()
            .unwrap_or("Anthropic stream error");
        match error_type {
            Some("authentication_error" | "permission_error") => ProtocolError::Auth {
                message: message.to_string(),
            },
            Some("rate_limit_error") => ProtocolError::RateLimited {
                message: message.to_string(),
            },
            Some("api_error") => ProtocolError::Upstream {
                status: 500,
                message: message.to_string(),
            },
            Some("overloaded_error") => ProtocolError::Upstream {
                status: 529,
                message: message.to_string(),
            },
            Some(
                error_type @ ("invalid_request_error"
                | "request_too_large"
                | "not_found_error"
                | "billing_error"),
            ) => ProtocolError::InvalidRequest(format!("{error_type}: {message}")),
            Some(error_type) => ProtocolError::InvalidResponse(format!("{error_type}: {message}")),
            None => ProtocolError::InvalidResponse(message.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sse::Decoder, test_support};
    use ash_core::{Content, ModelItem, ToolCallId};

    #[test]
    fn preserves_signed_and_redacted_thinking_from_streamed_blocks() {
        let mut decoder = AnthropicDecoder::default().with_model("claude");
        for event in [
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "checking"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "signed-"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "payload"}}),
        ] {
            decoder.decode(&event.to_string()).unwrap();
        }
        let sse::DecodeResult::Continue(events) = decoder
            .decode(r#"{"type":"content_block_stop","index":0}"#)
            .unwrap()
        else {
            panic!("expected continuation")
        };
        assert_eq!(
            events,
            vec![ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "anthropic".into(),
                model: "claude".into(),
                data: json!({"type": "thinking", "thinking": "checking", "signature": "signed-payload"}),
            })]
        );
        let redacted = json!({"type": "redacted_thinking", "data": "opaque"});
        decoder
            .decode(
                &json!({"type": "content_block_start", "index": 1, "content_block": redacted})
                    .to_string(),
            )
            .unwrap();
        let sse::DecodeResult::Continue(events) = decoder
            .decode(r#"{"type":"content_block_stop","index":1}"#)
            .unwrap()
        else {
            panic!("expected continuation")
        };
        assert!(matches!(&events[0], ModelEvent::Continuation(value) if value.data == redacted));
    }

    #[test]
    fn omits_thinking_without_a_signature_from_continuations() {
        let mut decoder = AnthropicDecoder::default();
        decoder.decode(r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"private"}}"#).unwrap();

        let result = decoder
            .decode(r#"{"type":"content_block_stop","index":0}"#)
            .unwrap();

        assert!(matches!(result, sse::DecodeResult::Continue(items) if items.is_empty()));
    }

    #[test]
    fn omits_thinking_with_an_empty_signature_from_continuations() {
        let mut decoder = AnthropicDecoder::default();
        decoder.decode(r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"private","signature":""}}"#).unwrap();

        let result = decoder
            .decode(r#"{"type":"content_block_stop","index":0}"#)
            .unwrap();

        assert!(matches!(result, sse::DecodeResult::Continue(items) if items.is_empty()));
    }

    #[test]
    fn unsigned_thinking_preserves_reasoning_text_and_tool_calls_until_message_stop() {
        let mut decoder = AnthropicDecoder::default();
        let mut items = Vec::new();
        for event in [
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "checking"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Let me read that."}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_123", "name": "read"}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\"README.md\"}"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
        ] {
            let sse::DecodeResult::Continue(events) = decoder.decode(&event.to_string()).unwrap()
            else {
                panic!("expected the stream to continue");
            };
            items.extend(events);
        }

        assert_eq!(
            items,
            vec![
                ModelEvent::Reasoning("checking".into()),
                ModelEvent::Text("Let me read that.".into()),
                ModelEvent::ToolCall {
                    id: ToolCallId::from_provider("toolu_123"),
                    name: "read".into(),
                    arguments: json!({"path": "README.md"}).to_string(),
                },
            ]
        );
        assert!(matches!(
            decoder.decode(r#"{"type":"message_stop"}"#).unwrap(),
            sse::DecodeResult::Close(_)
        ));
        assert_eq!(decoder.finalize().unwrap().1, Some(StopReason::EndTurn));
    }

    #[test]
    fn aggregates_tool_arguments_and_preserves_provider_id() {
        let mut decoder = AnthropicDecoder::default();
        decoder
            .decode(
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_123","name":"read"}}"#,
            )
            .unwrap();
        decoder
            .decode(
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            )
            .unwrap();
        decoder
            .decode(
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"README.md\"}"}}"#,
            )
            .unwrap();
        let result = decoder
            .decode(r#"{"type":"content_block_stop","index":1}"#)
            .unwrap();
        let sse::DecodeResult::Continue(items) = result else {
            panic!("expected the stream to continue");
        };

        assert_eq!(
            items,
            vec![ModelEvent::ToolCall {
                id: ToolCallId::from_provider("toolu_123"),
                name: "read".into(),
                arguments: json!({"path": "README.md"}).to_string(),
            }]
        );
    }

    #[test]
    fn rejects_message_stop_without_a_semantic_stop_reason() {
        let mut decoder = AnthropicDecoder::default();

        let result = decoder.decode(r#"{"type":"message_stop"}"#);

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn message_stop_finishes_after_a_semantic_stop_reason() {
        let mut decoder = AnthropicDecoder::default();
        decoder
            .decode(
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
            )
            .unwrap();

        let result = decoder.decode(r#"{"type":"message_stop"}"#).unwrap();

        assert!(matches!(result, sse::DecodeResult::Close(items)
        if items == vec![ModelEvent::Usage(ash_core::ModelUsage {
            output_tokens: Some(1), complete: true, ..ash_core::ModelUsage::default()
        })]));
        assert_eq!(decoder.finalize().unwrap().1, Some(StopReason::EndTurn));
    }

    #[test]
    fn preserves_unknown_stop_reason() {
        let mut decoder = AnthropicDecoder::default();
        decoder
            .decode(
                r#"{"type":"message_delta","delta":{"stop_reason":"model_context_window_exceeded"}}"#,
            )
            .unwrap();
        decoder.decode(r#"{"type":"message_stop"}"#).unwrap();

        assert_eq!(
            decoder.finalize().unwrap().1,
            Some(StopReason::Other(
                "model_context_window_exceeded".to_string()
            ))
        );
    }

    #[test]
    fn maps_max_tokens_stop_reason() {
        let mut decoder = AnthropicDecoder::default();
        decoder
            .decode(r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#)
            .unwrap();
        decoder.decode(r#"{"type":"message_stop"}"#).unwrap();

        assert_eq!(decoder.finalize().unwrap().1, Some(StopReason::MaxTokens));
    }

    #[test]
    fn maps_overload_and_rate_limit_stream_errors_to_retryable_categories() {
        let overloaded = AnthropicDecoder::default().decode(
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        );
        let rate_limited = AnthropicDecoder::default().decode(
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down"}}"#,
        );

        assert!(matches!(
            overloaded,
            Err(ProtocolError::Upstream { status: 529, message }) if message == "Overloaded"
        ));
        assert!(matches!(
            rate_limited,
            Err(ProtocolError::RateLimited { message }) if message == "Slow down"
        ));
    }

    #[test]
    fn maps_non_retryable_stream_errors_without_losing_details() {
        let invalid = AnthropicDecoder::default().decode(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"Bad request"}}"#,
        );
        let unknown = AnthropicDecoder::default()
            .decode(r#"{"type":"error","error":{"type":"new_error","message":"New failure"}}"#);

        assert!(matches!(
            invalid,
            Err(ProtocolError::InvalidRequest(message))
                if message == "invalid_request_error: Bad request"
        ));
        assert!(matches!(
            unknown,
            Err(ProtocolError::InvalidResponse(message)) if message == "new_error: New failure"
        ));
    }

    #[test]
    fn rejects_tool_use_without_a_block_index() {
        let mut decoder = AnthropicDecoder::default();

        let result = decoder.decode(
            r#"{"type":"content_block_start","content_block":{"type":"tool_use","id":"toolu_123","name":"read"}}"#,
        );

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn rejects_message_stop_with_an_unfinished_tool_call() {
        let mut decoder = AnthropicDecoder::default();
        decoder
            .decode(
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_123","name":"read"}}"#,
            )
            .unwrap();

        let result = decoder.decode(r#"{"type":"message_stop"}"#);

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn uses_the_default_output_limit() {
        let request = test_support::request(Vec::new());

        let body = build_request(request.view());

        assert_eq!(body["max_tokens"], DEFAULT_MAX_OUTPUT_TOKENS);
        assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));
    }

    #[test]
    fn honors_an_explicit_output_limit() {
        let mut request = test_support::request(Vec::new());
        request.max_tokens = Some(1_024);

        let body = build_request(request.view());

        assert_eq!(body["max_tokens"], 1_024);
    }

    #[test]
    fn preserves_signed_thinking_and_redacted_blocks_in_history() {
        let thinking = json!({"type": "thinking", "thinking": "private reasoning", "signature": "opaque-signature"});
        let redacted = json!({"type": "redacted_thinking", "data": "opaque-data"});
        let request = test_support::request(vec![
            ModelItem::Thought {
                text: "private reasoning".into(),
                elapsed_seconds: 2,
            },
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "anthropic".into(),
                model: "test".into(),
                data: thinking.clone(),
            }),
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "anthropic".into(),
                model: "test".into(),
                data: redacted.clone(),
            }),
            ModelItem::Text("visible answer".into()),
        ]);
        let body = build_request(request.view());
        let content = &body["messages"][1]["content"];
        assert_eq!(content[0], thinking);
        assert_eq!(content[1], redacted);
        assert_eq!(content[2]["text"], "visible answer");
        let mut switched = request;
        switched.model = ash_core::ModelId::new("another-model");
        assert_eq!(
            build_request(switched.view())["messages"][1]["content"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn keeps_each_tool_result_next_to_its_own_call() {
        let request = test_support::request(vec![
            test_support::tool_result("call_1", Ok(test_support::output("first", Vec::new()))),
            test_support::tool_result("call_2", Ok(test_support::output("second", Vec::new()))),
        ]);

        let body = build_request(request.view());

        assert_eq!(body["messages"].as_array().unwrap().len(), 5);
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(body["messages"][3]["content"][0]["id"], "call_2");
        assert_eq!(body["messages"][4]["role"], "user");
        assert_eq!(body["messages"][2]["content"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(body["messages"][4]["content"][0]["tool_use_id"], "call_2");
    }

    #[test]
    fn sends_raw_tool_error_with_is_error() {
        let request = test_support::request(vec![test_support::tool_result(
            "call",
            Err("permission denied".into()),
        )]);

        let body = build_request(request.view());
        let result = &body["messages"][2]["content"][0];

        assert_eq!(result["content"][0]["text"], "permission denied");
        assert_eq!(result["is_error"], true);
    }

    #[test]
    fn sends_image_only_tool_results_without_an_empty_text_block() {
        // MCP image-only results have empty output.text and an image attachment.
        let request = test_support::request(vec![test_support::tool_result(
            "call",
            Ok(test_support::output(
                "",
                vec![Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
            )),
        )]);

        let body = build_request(request.view());

        assert_eq!(
            body["messages"][2]["content"][0],
            json!({
                "type": "tool_result",
                "tool_use_id": "call",
                "content": [{
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/png", "data": "AQID"},
                }],
                "is_error": false,
            })
        );
    }

    #[test]
    fn omits_empty_text_blocks_without_reordering_tool_content() {
        let request = test_support::request(vec![test_support::tool_result(
            "call",
            Ok(test_support::output(
                "head",
                vec![
                    Content::Image {
                        media_type: "image/png".into(),
                        data: vec![1, 2, 3].into(),
                    },
                    Content::Text("[truncated]".into()),
                    // Cross-block head/tail truncation can empty intermediate blocks.
                    Content::Text(String::new()),
                    Content::Image {
                        media_type: "image/jpeg".into(),
                        data: vec![4, 5, 6].into(),
                    },
                    Content::Text(String::new()),
                    Content::Text("tail".into()),
                    Content::Text(" ".into()),
                    Content::Text(String::new()),
                ],
            )),
        )]);

        let body = build_request(request.view());

        assert_eq!(
            body["messages"][2]["content"][0]["content"],
            json!([
                {"type": "text", "text": "head"},
                {
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/png", "data": "AQID"},
                },
                {"type": "text", "text": "[truncated]"},
                {
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/jpeg", "data": "BAUG"},
                },
                {"type": "text", "text": "tail"},
                {"type": "text", "text": " "},
            ])
        );
    }

    #[test]
    fn sends_empty_tool_results_as_empty_content() {
        for output in [
            ash_core::ToolOutput::default(),
            test_support::output("", vec![Content::Text(String::new())]),
        ] {
            let request =
                test_support::request(vec![test_support::tool_result("call", Ok(output))]);

            let body = build_request(request.view());

            assert_eq!(
                body["messages"][2]["content"][0],
                json!({
                    "type": "tool_result",
                    "tool_use_id": "call",
                    "content": [],
                    "is_error": false,
                })
            );
        }
    }

    #[test]
    fn preserves_is_error_for_empty_tool_errors() {
        let request =
            test_support::request(vec![test_support::tool_result("call", Err(String::new()))]);

        let body = build_request(request.view());

        assert_eq!(
            body["messages"][2]["content"][0],
            json!({
                "type": "tool_result",
                "tool_use_id": "call",
                "content": [],
                "is_error": true,
            })
        );
    }

    #[test]
    fn sends_tool_images_inside_the_anthropic_tool_result() {
        let request = test_support::request(vec![test_support::tool_result(
            "call",
            Ok(test_support::output(
                "Read image file [image/png]",
                vec![Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                }],
            )),
        )]);

        let body = build_request(request.view());

        assert_eq!(
            body["messages"][2]["content"][0]["content"][1]["type"],
            "image"
        );
        assert_eq!(
            body["messages"][2]["content"][0]["content"][1]["source"]["data"],
            "AQID"
        );
    }
}
