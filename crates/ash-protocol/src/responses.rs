use std::collections::{BTreeMap, BTreeSet};

use ash_core::{ModelItem, ProtocolError, StopReason};
use serde_json::{json, Map, Value};
use std::sync::Arc;

use crate::{
    content_value, context_messages, image_data_url, pending_calls::PendingCall, sse,
    usage::openai_usage,
};
use ash_core::{ModelEvent, ModelRequestRef};

pub(crate) const CONTINUATION_PROTOCOL: &str = "responses";

pub(crate) fn build_request(req: ModelRequestRef<'_>) -> Map<String, Value> {
    let mut input = Vec::new();
    if let Some(summary) = req.context.summary() {
        input.push(json!({"role": "assistant", "content": summary}));
    }
    for (message_input, items) in context_messages(req.context) {
        input.push(json!({
            "role": "user",
            "content": responses_content(&message_input.content),
        }));
        push_items(&mut input, items, req.model.as_str());
    }

    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": crate::tool_schema::parameters(&tool.parameters_schema),
            })
        })
        .collect();
    let mut body = Map::from_iter([
        ("model".into(), req.model.as_str().into()),
        ("input".into(), Value::Array(input)),
        ("stream".into(), true.into()),
    ]);
    if let Some(system) = &req.system {
        body.insert("instructions".into(), json!(system));
    }
    if let Some(session_id) = req.session_id {
        body.insert("prompt_cache_key".into(), session_id.to_string().into());
    }
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(max_tokens) = req.max_tokens {
        body.insert("max_output_tokens".into(), max_tokens.into());
    }
    body
}

fn push_items(input: &mut Vec<Value>, items: &[Arc<ModelItem>], model: &str) {
    let mut text = String::new();
    for item in items {
        if let ModelItem::Text(value) = item.as_ref() {
            text.push_str(value);
            continue;
        }
        if !text.is_empty() {
            input.push(json!({"role": "assistant", "content": std::mem::take(&mut text)}));
        }
        match item.as_ref() {
            ModelItem::Input(value) => {
                input.push(json!({"role":"user", "content": responses_content(&value.content)}));
            }
            ModelItem::Context(update) => {
                input.push(json!({"role":"user", "content":responses_content(&update.model_input().content)}));
            }
            ModelItem::Continuation(data)
                if data.protocol == CONTINUATION_PROTOCOL && data.model == model =>
            {
                input.push(data.data.clone())
            }
            ModelItem::ToolCall(call) => {
                input.push(json!({
                    "type": "function_call", "call_id": call.id.as_str(),
                    "name": call.name, "arguments": call.arguments.to_string(),
                }));
                let (output, attachments) = crate::split_tool_output(call);
                input.push(json!({
                    "type": "function_call_output", "call_id": call.id.as_str(), "output": output,
                }));
                if !attachments.is_empty() {
                    input.push(json!({"role": "user", "content": responses_content(&attachments)}));
                }
            }
            ModelItem::Text(_)
            | ModelItem::Thought { .. }
            | ModelItem::Continuation(_)
            | ModelItem::ResponseEnd
            | ModelItem::ContinuationReset => {}
        }
    }
    if !text.is_empty() {
        input.push(json!({"role": "assistant", "content": text}));
    }
}

fn responses_content(contents: &[ash_core::Content]) -> Value {
    content_value(contents, "input_text", |media_type, data| {
        json!({
            "type": "input_image",
            "image_url": image_data_url(media_type, data),
        })
    })
}

#[derive(Default)]
pub struct ResponsesDecoder {
    model: String,
    calls: BTreeMap<ResponseItemKey, PendingCall>,
    emitted_calls: BTreeSet<ResponseItemKey>,
    output_keys: BTreeMap<u64, ResponseItemKey>,
    streamed_reasoning_summaries: BTreeSet<u64>,
    refusal_parts: BTreeSet<(u64, u64)>,
    completed: Option<StopReason>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ResponseItemKey {
    Id(String),
    OutputIndex(u64),
}

impl ResponsesDecoder {
    pub fn with_model(mut self, model: &str) -> Self {
        self.model = model.to_string();
        self
    }
    fn raw_key(event: &Value) -> Result<ResponseItemKey, ProtocolError> {
        if let Some(id) = event["item_id"].as_str() {
            return Ok(ResponseItemKey::Id(id.to_string()));
        }
        event["output_index"]
            .as_u64()
            .map(ResponseItemKey::OutputIndex)
            .ok_or_else(|| {
                ProtocolError::InvalidResponse(
                    "Responses function-call event is missing item_id and output_index".to_string(),
                )
            })
    }

    fn key(&self, event: &Value) -> Result<ResponseItemKey, ProtocolError> {
        match Self::raw_key(event)? {
            ResponseItemKey::OutputIndex(index) => Ok(self
                .output_keys
                .get(&index)
                .cloned()
                .unwrap_or(ResponseItemKey::OutputIndex(index))),
            key @ ResponseItemKey::Id(_) => Ok(key),
        }
    }

    fn item_key(&mut self, event: &Value) -> Result<ResponseItemKey, ProtocolError> {
        let key = if let Some(id) = event["item"]["id"].as_str() {
            ResponseItemKey::Id(id.to_string())
        } else {
            Self::raw_key(event)?
        };
        if let Some(index) = event["output_index"].as_u64() {
            self.bind_output_index(index, key.clone());
        }
        Ok(key)
    }

    fn bind_output_index(&mut self, index: u64, key: ResponseItemKey) {
        let old_key = ResponseItemKey::OutputIndex(index);
        self.output_keys.insert(index, key.clone());
        if old_key == key {
            return;
        }
        if let Some(call) = self.calls.remove(&old_key) {
            self.calls.entry(key.clone()).or_default().merge(call);
        }
        if self.emitted_calls.remove(&old_key) {
            self.emitted_calls.insert(key);
        }
    }

    fn summary_index(event: &Value) -> Result<u64, ProtocolError> {
        event["summary_index"].as_u64().ok_or_else(|| {
            ProtocolError::InvalidResponse(
                "Responses reasoning event is missing summary_index".to_string(),
            )
        })
    }

    fn emit_call(&mut self, key: &ResponseItemKey) -> Result<Option<ModelEvent>, ProtocolError> {
        if self.emitted_calls.contains(key) {
            self.calls.remove(key);
            return Ok(None);
        }
        let Some(call) = self.calls.remove(key) else {
            return Ok(None);
        };
        let item = call.finish("Responses")?;
        self.emitted_calls.insert(key.clone());
        Ok(Some(item))
    }
}

impl sse::Decoder for ResponsesDecoder {
    fn decode(&mut self, data: &str) -> Result<sse::DecodeResult, ProtocolError> {
        if data == "[DONE]" {
            return Ok(sse::DecodeResult::Close(Vec::new()));
        }
        let event: Value = serde_json::from_str(data)
            .map_err(|error| ProtocolError::InvalidResponse(error.to_string()))?;
        let mut items = Vec::new();
        let event_type = event["type"].as_str().ok_or_else(|| {
            ProtocolError::InvalidResponse("Responses event is missing type".to_string())
        })?;
        let usage = event["response"].get("usage").unwrap_or(&event["usage"]);
        if !usage.is_null() {
            let complete = matches!(
                event_type,
                "response.completed" | "response.incomplete" | "response.failed"
            );
            items.push(ModelEvent::Usage(openai_usage(usage, false, complete)));
        }
        match event_type {
            "response.output_text.delta" => Self::output_text_delta(&event, &mut items),
            "response.refusal.delta" => self.refusal_delta(&event, &mut items)?,
            "response.refusal.done" => self.refusal_done(&event, &mut items)?,
            "response.reasoning_summary_text.delta" => {
                self.reasoning_summary_delta(&event, &mut items)?;
            }
            "response.reasoning_summary_text.done" => {
                self.reasoning_summary_done(&event, &mut items)?;
            }
            "response.output_item.added" => self.output_item_added(&event)?,
            "response.function_call_arguments.delta" => {
                self.function_call_arguments_delta(&event)?;
            }
            "response.function_call_arguments.done" => {
                self.function_call_arguments_done(&event, &mut items)?;
            }
            "response.output_item.done" => self.output_item_done(&event, &mut items)?,
            "response.completed" => {
                if let Err(error) = self.finish(&event, StopReason::EndTurn) {
                    return if items.is_empty() {
                        Err(error)
                    } else {
                        Ok(sse::DecodeResult::Error(items, error))
                    };
                }
                return Ok(sse::DecodeResult::Close(items));
            }
            "response.incomplete" => {
                let reason = event["response"]["incomplete_details"]["reason"]
                    .as_str()
                    .filter(|reason| !reason.trim().is_empty())
                    .ok_or_else(|| {
                        ProtocolError::InvalidResponse(
                            "Responses incomplete event is missing a reason".to_string(),
                        )
                    })?;
                let stop = match reason {
                    "max_output_tokens" => StopReason::MaxTokens,
                    other => StopReason::Other(other.to_string()),
                };
                if let Err(error) = self.finish(&event, stop) {
                    return if items.is_empty() {
                        Err(error)
                    } else {
                        Ok(sse::DecodeResult::Error(items, error))
                    };
                }
                return Ok(sse::DecodeResult::Close(items));
            }
            "error" | "response.failed" if !items.is_empty() => {
                return Ok(sse::DecodeResult::Error(items, Self::stream_error(&event)));
            }
            "error" | "response.failed" => return Err(Self::stream_error(&event)),
            _ => {}
        }
        Ok(sse::DecodeResult::Continue(items))
    }

    fn finalize(self) -> Result<(Vec<ModelEvent>, Option<StopReason>), ProtocolError> {
        Ok((Vec::new(), self.completed))
    }
}

impl ResponsesDecoder {
    fn refusal_key(event: &Value) -> Result<(u64, u64), ProtocolError> {
        let index = |field: &str| {
            event[field].as_u64().ok_or_else(|| {
                ProtocolError::InvalidResponse(format!(
                    "Responses refusal event is missing {field}"
                ))
            })
        };
        Ok((index("output_index")?, index("content_index")?))
    }

    fn refusal_delta(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        if let Some(delta) = event["delta"].as_str().filter(|text| !text.is_empty()) {
            self.refusal_parts.insert(Self::refusal_key(event)?);
            items.push(ModelEvent::Text(delta.to_string()));
        }
        Ok(())
    }

    fn refusal_done(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        if let Some(refusal) = event["refusal"].as_str().filter(|text| !text.is_empty()) {
            if self.refusal_parts.insert(Self::refusal_key(event)?) {
                items.push(ModelEvent::Text(refusal.to_string()));
            }
        }
        Ok(())
    }

    fn output_text_delta(event: &Value, items: &mut Vec<ModelEvent>) {
        if let Some(delta) = event["delta"].as_str() {
            items.push(ModelEvent::Text(delta.to_string()));
        }
    }

    fn reasoning_summary_delta(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        if let Some(delta) = event["delta"].as_str() {
            self.streamed_reasoning_summaries
                .insert(Self::summary_index(event)?);
            items.push(ModelEvent::Reasoning(delta.to_string()));
        }
        Ok(())
    }

    fn reasoning_summary_done(
        &self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        let summary_index = Self::summary_index(event)?;
        if !self.streamed_reasoning_summaries.contains(&summary_index) {
            if let Some(text) = event["text"].as_str() {
                items.push(ModelEvent::Reasoning(text.to_string()));
            }
        }
        Ok(())
    }

    fn output_item_added(&mut self, event: &Value) -> Result<(), ProtocolError> {
        let item = &event["item"];
        if item["type"].as_str() == Some("reasoning") {
            // A new reasoning item starts a fresh summary sequence and may
            // reuse summary indices from the previous item, so drop the
            // tracking before its deltas arrive.
            self.streamed_reasoning_summaries.clear();
        } else if item["type"].as_str() == Some("function_call") {
            let key = self.item_key(event)?;
            self.calls.entry(key).or_default().apply_item(item, false);
        }
        Ok(())
    }

    fn function_call_arguments_delta(&mut self, event: &Value) -> Result<(), ProtocolError> {
        let key = self.key(event)?;
        if let Some(delta) = event["delta"].as_str() {
            self.calls.entry(key).or_default().append_arguments(delta);
        }
        Ok(())
    }

    fn function_call_arguments_done(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        let key = self.key(event)?;
        let call = self.calls.entry(key.clone()).or_default();
        if let Some(arguments) = event["arguments"].as_str() {
            call.set_arguments(arguments);
        }
        if let Some(name) = event["name"].as_str() {
            call.set_name(name);
        }
        if let Some(call_id) = event["call_id"].as_str() {
            call.set_id(call_id);
        }
        if let Some(item) = self.emit_call(&key)? {
            items.push(item);
        }
        Ok(())
    }

    fn output_item_done(
        &mut self,
        event: &Value,
        items: &mut Vec<ModelEvent>,
    ) -> Result<(), ProtocolError> {
        let item = &event["item"];
        if item["type"].as_str() == Some("reasoning") {
            items.push(ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: CONTINUATION_PROTOCOL.into(),
                model: self.model.clone(),
                data: item.clone(),
            }));
        }
        if item["type"].as_str() == Some("function_call") {
            let key = self.item_key(event)?;
            self.calls
                .entry(key.clone())
                .or_default()
                .apply_item(item, true);
            if let Some(call) = self.emit_call(&key)? {
                items.push(call);
            }
        }
        Ok(())
    }

    fn finish(&mut self, event: &Value, stop: StopReason) -> Result<(), ProtocolError> {
        if !self.calls.is_empty() {
            return Err(ProtocolError::InvalidResponse(
                "Responses API stopped with an unfinished tool call".to_string(),
            ));
        }
        let response = &event["response"];
        tracing::debug!(
            output_items = response["output"].as_array().map_or(0, Vec::len),
            output_tools = response["output"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["type"] == "function_call")
                .count(),
            "Responses completion structure"
        );
        self.completed = Some(stop);
        Ok(())
    }

    fn stream_error(event: &Value) -> ProtocolError {
        let error = event["response"].get("error").unwrap_or(event);
        if let Some(error) = crate::error::provider_context_limit(error) {
            return error;
        }
        let code = error["code"].as_str();
        let message = error["message"]
            .as_str()
            .unwrap_or("Responses API stream failed");
        match code {
            Some("server_is_overloaded") => ProtocolError::Upstream {
                status: 503,
                message: message.to_string(),
            },
            Some("rate_limit_exceeded" | "rate_limit_error") => ProtocolError::RateLimited {
                message: message.to_string(),
            },
            _ => ProtocolError::InvalidResponse(
                code.map_or_else(|| message.to_string(), |code| format!("{code}: {message}")),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sse::Decoder, test_support};
    use ash_core::{Content, ModelItem, ToolCallId};

    #[test]
    fn streams_refusal_once_and_finishes_normally() {
        let mut decoder = ResponsesDecoder::default();
        let mut events = Vec::new();
        for (event_type, text) in [
            ("response.refusal.delta", "I cannot "),
            ("response.refusal.delta", "help with that request."),
            ("response.refusal.done", "I cannot help with that request."),
        ] {
            let field = if event_type.ends_with("delta") {
                "delta"
            } else {
                "refusal"
            };
            let event = json!({
                "type": event_type,
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                field: text,
            });
            let sse::DecodeResult::Continue(items) = decoder.decode(&event.to_string()).unwrap()
            else {
                panic!("expected the stream to continue");
            };
            events.extend(items);
        }
        assert_eq!(
            events,
            vec![
                ModelEvent::Text("I cannot ".into()),
                ModelEvent::Text("help with that request.".into()),
            ]
        );
        assert!(matches!(
            decoder
                .decode(r#"{"type":"response.completed","response":{"output":[]}}"#)
                .unwrap(),
            sse::DecodeResult::Close(_)
        ));
        assert_eq!(
            decoder.finalize().unwrap(),
            (Vec::new(), Some(StopReason::EndTurn))
        );
    }

    #[test]
    fn refusal_done_fallback_is_independent_for_each_content_part() {
        let mut decoder = ResponsesDecoder::default();
        let mut events = Vec::new();
        for (output_index, content_index, refusal) in [
            (0, 0, "First refusal"),
            (0, 0, "First refusal"),
            (0, 1, "Second refusal"),
            (1, 0, "Third refusal"),
        ] {
            let event = json!({
                "type": "response.refusal.done",
                "output_index": output_index,
                "content_index": content_index,
                "refusal": refusal,
            });
            let sse::DecodeResult::Continue(items) = decoder.decode(&event.to_string()).unwrap()
            else {
                panic!("expected the stream to continue");
            };
            events.extend(items);
        }
        assert_eq!(
            events,
            vec![
                ModelEvent::Text("First refusal".into()),
                ModelEvent::Text("Second refusal".into()),
                ModelEvent::Text("Third refusal".into()),
            ]
        );
    }

    #[test]
    fn completed_reasoning_preserves_encrypted_content_and_provenance() {
        let mut decoder = ResponsesDecoder::default().with_model("o3");
        let item = json!({"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "opaque"});
        let event = json!({"type": "response.output_item.done", "output_index": 0, "item": item});
        let sse::DecodeResult::Continue(events) = decoder.decode(&event.to_string()).unwrap()
        else {
            panic!("expected continuation")
        };
        assert_eq!(
            events,
            vec![ModelEvent::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "responses".into(),
                model: "o3".into(),
                data: item
            })]
        );
    }

    #[test]
    fn emits_one_call_for_many_argument_deltas() {
        let mut decoder = ResponsesDecoder::default();
        decoder
            .decode(
                r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":""}}"#,
            )
            .unwrap();
        decoder
            .decode(
                r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":"}"#,
            )
            .unwrap();
        decoder
            .decode(
                r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"Cargo.toml\"}"}"#,
            )
            .unwrap();
        let result = decoder
            .decode(
                r#"{"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"path\":\"Cargo.toml\"}"}"#,
            )
            .unwrap();
        let sse::DecodeResult::Continue(items) = result else {
            panic!("expected the stream to continue");
        };

        assert_eq!(
            items,
            vec![ModelEvent::ToolCall {
                id: ToolCallId::from_provider("call_1"),
                name: "read".into(),
                arguments: json!({"path": "Cargo.toml"}).to_string(),
            }]
        );

        let duplicate = decoder
            .decode(
                r#"{"type":"response.output_item.done","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":"{\"path\":\"Cargo.toml\"}"}}"#,
            )
            .unwrap();
        assert!(matches!(duplicate, sse::DecodeResult::Continue(items) if items.is_empty()));
    }

    #[test]
    fn normalizes_function_call_output_index_to_item_id() {
        let mut decoder = ResponsesDecoder::default();
        decoder
            .decode(
                r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":""}}"#,
            )
            .unwrap();
        decoder
            .decode(
                r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"path\":\"Cargo.toml\"}"}"#,
            )
            .unwrap();
        let result = decoder
            .decode(
                r#"{"type":"response.function_call_arguments.done","output_index":0,"arguments":"{\"path\":\"Cargo.toml\"}"}"#,
            )
            .unwrap();
        let sse::DecodeResult::Continue(items) = result else {
            panic!("expected the stream to continue");
        };

        assert_eq!(
            items,
            vec![ModelEvent::ToolCall {
                id: ToolCallId::from_provider("call_1"),
                name: "read".into(),
                arguments: json!({"path": "Cargo.toml"}).to_string(),
            }]
        );
    }

    #[test]
    fn emits_reasoning_summary_deltas_without_repeating_done_text() {
        let mut decoder = ResponsesDecoder::default();
        let delta = decoder
            .decode(
                r#"{"type":"response.reasoning_summary_text.delta","summary_index":0,"delta":"checking"}"#,
            )
            .unwrap();
        let done = decoder
            .decode(
                r#"{"type":"response.reasoning_summary_text.done","item_id":"rs_1","summary_index":0,"text":"checking"}"#,
            )
            .unwrap();

        assert!(matches!(
            delta,
            sse::DecodeResult::Continue(items)
                if items == vec![ModelEvent::Reasoning("checking".into())]
        ));
        assert!(matches!(done, sse::DecodeResult::Continue(items) if items.is_empty()));
    }

    #[test]
    fn emits_atomic_reasoning_summaries_when_no_deltas_arrive() {
        let mut decoder = ResponsesDecoder::default();
        let result = decoder
            .decode(
                r#"{"type":"response.reasoning_summary_text.done","item_id":"rs_1","summary_index":0,"text":"checked"}"#,
            )
            .unwrap();
        let sse::DecodeResult::Continue(items) = result else {
            panic!("expected the stream to continue");
        };

        assert_eq!(items, vec![ModelEvent::Reasoning("checked".into())]);
    }

    #[test]
    fn completed_response_finishes_the_decoder() {
        let mut decoder = ResponsesDecoder::default();

        let result = decoder
            .decode(r#"{"type":"response.completed","response":{}}"#)
            .unwrap();

        assert!(matches!(result, sse::DecodeResult::Close(items) if items.is_empty()));
        assert_eq!(decoder.finalize().unwrap().1, Some(StopReason::EndTurn));
    }

    #[test]
    fn incomplete_response_preserves_known_and_unknown_reasons() {
        let mut max_tokens = ResponsesDecoder::default();
        max_tokens
            .decode(
                r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#,
            )
            .unwrap();
        assert_eq!(
            max_tokens.finalize().unwrap().1,
            Some(StopReason::MaxTokens)
        );

        let mut unknown = ResponsesDecoder::default();
        unknown
            .decode(
                r#"{"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}}"#,
            )
            .unwrap();
        assert_eq!(
            unknown.finalize().unwrap().1,
            Some(StopReason::Other("content_filter".to_string()))
        );
    }

    #[test]
    fn rejects_incomplete_response_without_a_reason() {
        let result =
            ResponsesDecoder::default().decode(r#"{"type":"response.incomplete","response":{}}"#);

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn maps_server_overload_to_a_retryable_upstream_error() {
        let mut decoder = ResponsesDecoder::default();

        let result = decoder.decode(
            r#"{"type":"error","code":"server_is_overloaded","message":"Our servers are currently overloaded. Please try again later."}"#,
        );

        assert!(matches!(
            result,
            Err(ProtocolError::Upstream { status: 503, message })
                if message == "Our servers are currently overloaded. Please try again later."
        ));
    }

    #[test]
    fn maps_rate_limit_stream_errors_to_the_retryable_category() {
        let mut decoder = ResponsesDecoder::default();

        let result = decoder
            .decode(r#"{"type":"error","code":"rate_limit_exceeded","message":"Slow down"}"#);

        assert!(matches!(
            result,
            Err(ProtocolError::RateLimited { message }) if message == "Slow down"
        ));
    }

    #[test]
    fn preserves_unknown_stream_error_details_without_retrying() {
        let mut decoder = ResponsesDecoder::default();

        let result = decoder
            .decode(r#"{"type":"error","code":"unexpected_error","message":"something failed"}"#);

        assert!(matches!(
            result,
            Err(ProtocolError::InvalidResponse(message))
                if message == "unexpected_error: something failed"
        ));
    }

    #[test]
    fn rejects_completed_response_with_an_unfinished_tool_call() {
        let mut decoder = ResponsesDecoder::default();
        decoder
            .decode(
                r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"fc_1","call_id":"call_1","name":"read","arguments":""}}"#,
            )
            .unwrap();

        let result = decoder.decode(r#"{"type":"response.completed","response":{}}"#);

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn rejects_function_call_event_without_a_key() {
        let mut decoder = ResponsesDecoder::default();

        let result =
            decoder.decode(r#"{"type":"response.function_call_arguments.delta","delta":"{}"}"#);

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn rejects_completed_function_call_without_a_name() {
        let mut decoder = ResponsesDecoder::default();

        let result = decoder.decode(
            r#"{"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{}"}"#,
        );

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn preserves_opaque_reasoning_items_and_their_order() {
        let data = json!({"type": "reasoning", "id": "rs_123", "summary": [{"type": "summary_text", "text": "private reasoning"}], "encrypted_content": "opaque"});
        let request = test_support::request(vec![
            ModelItem::Thought {
                text: "private reasoning".into(),
                elapsed_seconds: 2,
            },
            ModelItem::Continuation(ash_core::Continuation {
                tools_hash: None,
                protocol: "responses".into(),
                model: "test".into(),
                data: data.clone(),
            }),
            ModelItem::Text("visible answer".into()),
        ]);
        let body = build_request(request.view());
        assert_eq!(body["input"][1], data);
        assert_eq!(body["input"][2]["content"], "visible answer");
        let mut switched = request;
        switched.model = ash_core::ModelId::new("another-model");
        assert_eq!(
            build_request(switched.view())["input"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn routes_prompt_cache_by_session() {
        let mut request = test_support::request(Vec::new());
        let session_id = ash_core::SessionId::new();
        assert!(build_request(request.view())
            .get("prompt_cache_key")
            .is_none());

        request.session_id = Some(session_id);
        let body = build_request(request.view());
        assert_eq!(body["prompt_cache_key"], session_id.to_string());
    }

    #[test]
    fn preserves_text_only_tool_error_wire_format() {
        let request = test_support::request(vec![test_support::tool_result(
            "call",
            Err("permission denied".into()),
        )]);

        let body = build_request(request.view());

        assert_eq!(body["input"][2]["output"], "Error: permission denied");
    }

    #[test]
    fn sends_tool_image_after_its_function_output() {
        let request = test_support::request(vec![
            test_support::tool_result("first", Ok(test_support::output("first", Vec::new()))),
            test_support::tool_result(
                "second",
                Ok(test_support::output(
                    "second",
                    vec![Content::Image {
                        media_type: "image/png".into(),
                        data: vec![1, 2, 3].into(),
                    }],
                )),
            ),
        ]);

        let body = build_request(request.view());

        assert_eq!(body["input"][2]["type"], "function_call_output");
        assert_eq!(body["input"][3]["type"], "function_call");
        assert_eq!(body["input"][4]["type"], "function_call_output");
        assert_eq!(body["input"][5]["role"], "user");
        assert_eq!(
            body["input"][5]["content"][1]["image_url"],
            "data:image/png;base64,AQID"
        );
    }
}
