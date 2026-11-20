use std::collections::BTreeMap;

use ash_core::{ModelItem, ProtocolError, StopReason, ToolCall};
use serde_json::{json, Map, Value};
use std::sync::Arc;

use crate::{
    content_value, context_messages, image_data_url, pending_calls::PendingCall, sse,
    usage::openai_usage,
};
use ash_core::{ModelEvent, ModelRequestRef};

pub(crate) fn build_request(req: ModelRequestRef<'_>) -> Map<String, Value> {
    let mut messages = Vec::new();
    if let Some(system) = &req.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    if let Some(summary) = req.context.summary() {
        messages.push(json!({"role": "assistant", "content": summary}));
    }
    for (input, items) in context_messages(req.context) {
        messages.push(json!({"role": "user", "content": chat_content(&input.content)}));
        push_items(&mut messages, items);
    }

    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": crate::tool_schema::parameters(&tool.parameters_schema),
                }
            })
        })
        .collect();

    let mut body = Map::from_iter([
        ("model".into(), req.model.as_str().into()),
        ("messages".into(), Value::Array(messages)),
        ("stream".into(), true.into()),
        ("stream_options".into(), json!({"include_usage": true})),
    ]);
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(max_tokens) = req.max_tokens {
        body.insert("max_completion_tokens".into(), max_tokens.into());
    }
    body
}

fn push_items(messages: &mut Vec<Value>, items: &[Arc<ModelItem>]) {
    let mut text = String::new();
    let mut reasoning = String::new();
    for item in items {
        match item.as_ref() {
            ModelItem::Input(value) => {
                push_assistant(messages, &mut text, &mut reasoning, None);
                messages.push(json!({"role":"user", "content":chat_content(&value.content)}));
            }
            ModelItem::Context(update) => {
                push_assistant(messages, &mut text, &mut reasoning, None);
                messages.push(
                    json!({"role":"user", "content":chat_content(&update.model_input().content)}),
                );
            }
            ModelItem::Text(value) => text.push_str(value),
            ModelItem::Thought { text: value, .. } => reasoning.push_str(value),
            ModelItem::Continuation(_) => {}
            ModelItem::ResponseEnd | ModelItem::ContinuationReset => {
                push_assistant(messages, &mut text, &mut reasoning, None);
            }
            ModelItem::ToolCall(call) => {
                push_assistant(messages, &mut text, &mut reasoning, Some(call));
                let (output, attachments) = crate::split_tool_output(call);
                messages.push(json!({
                    "role": "tool", "tool_call_id": call.id.as_str(), "content": output,
                }));
                if !attachments.is_empty() {
                    messages.push(json!({"role": "user", "content": chat_content(&attachments)}));
                }
            }
        }
    }
    push_assistant(messages, &mut text, &mut reasoning, None);
}
fn push_assistant(
    messages: &mut Vec<Value>,
    text: &mut String,
    reasoning: &mut String,
    call: Option<&ToolCall>,
) {
    if text.is_empty() && reasoning.is_empty() && call.is_none() {
        return;
    }
    let mut assistant = json!({"role": "assistant", "content": std::mem::take(text)});
    if !reasoning.is_empty() {
        assistant["reasoning_content"] = json!(std::mem::take(reasoning));
    }
    if let Some(call) = call {
        assistant["tool_calls"] = json!([{
            "id": call.id.as_str(), "type": "function",
            "function": {"name": call.name, "arguments": call.arguments.to_string()},
        }]);
    }
    messages.push(assistant);
}

fn chat_content(contents: &[ash_core::Content]) -> Value {
    content_value(contents, "text", |media_type, data| {
        json!({
            "type": "image_url",
            "image_url": {
                "url": image_data_url(media_type, data),
            }
        })
    })
}

#[derive(Default)]
pub struct CompletionsDecoder {
    calls: BTreeMap<usize, PendingCall>,
    stop: Option<StopReason>,
}

impl CompletionsDecoder {
    fn tool_call_index(call: &Value) -> Result<usize, ProtocolError> {
        let index = call["index"].as_u64().ok_or_else(|| {
            ProtocolError::InvalidResponse(
                "Chat Completions tool-call delta is missing index".to_string(),
            )
        })?;
        usize::try_from(index).map_err(|_| {
            ProtocolError::InvalidResponse(
                "Chat Completions tool-call index is too large".to_string(),
            )
        })
    }
}

impl sse::Decoder for CompletionsDecoder {
    fn decode(&mut self, data: &str) -> Result<sse::DecodeResult, ProtocolError> {
        if data == "[DONE]" {
            return Ok(sse::DecodeResult::Close(Vec::new()));
        }

        let chunk: Value = serde_json::from_str(data)
            .map_err(|error| ProtocolError::InvalidResponse(error.to_string()))?;
        let mut items = Vec::new();
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            let complete = self.stop.is_some()
                || chunk["choices"].as_array().is_some_and(Vec::is_empty)
                || chunk["choices"][0]["finish_reason"].as_str().is_some();
            items.push(ModelEvent::Usage(openai_usage(usage, true, complete)));
        }

        if chunk.get("error").is_some_and(|error| !error.is_null()) {
            let error = stream_error(&chunk);
            return if items.is_empty() {
                Err(error)
            } else {
                Ok(sse::DecodeResult::Error(items, error))
            };
        }
        let Some(choice) = chunk["choices"]
            .as_array()
            .and_then(|choices| choices.first())
        else {
            return Ok(sse::DecodeResult::Continue(items));
        };
        let delta = &choice["delta"];
        if let Some(reasoning) = ["reasoning_content", "reasoning", "thinking"]
            .into_iter()
            .find_map(|field| delta[field].as_str())
            .filter(|reasoning| !reasoning.is_empty())
        {
            items.push(ModelEvent::Reasoning(reasoning.to_string()));
        }
        if let Some(content) = delta["content"]
            .as_str()
            .filter(|content| !content.is_empty())
        {
            items.push(ModelEvent::Text(content.to_string()));
        }
        if let Some(refusal) = delta["refusal"]
            .as_str()
            .filter(|refusal| !refusal.is_empty())
        {
            items.push(ModelEvent::Text(refusal.to_string()));
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let entry = self.calls.entry(Self::tool_call_index(call)?).or_default();
                if let Some(id) = call["id"].as_str() {
                    entry.set_id(id);
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    entry.set_name(name);
                }
                if let Some(arguments) = call["function"]["arguments"].as_str() {
                    entry.append_arguments(arguments);
                }
            }
        }

        if let Some(reason) = choice["finish_reason"].as_str() {
            self.stop = Some(match reason {
                "stop" | "tool_calls" | "function_call" => StopReason::EndTurn,
                "length" => StopReason::MaxTokens,
                other => StopReason::Other(other.to_string()),
            });
        }
        Ok(sse::DecodeResult::Continue(items))
    }

    fn finalize(self) -> Result<(Vec<ModelEvent>, Option<StopReason>), ProtocolError> {
        let Self { calls, stop } = self;
        let Some(stop) = stop else {
            return Ok((Vec::new(), None));
        };
        let items = calls
            .into_values()
            .map(|call| call.finish("Chat Completions"))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((items, Some(stop)))
    }
}

fn stream_error(chunk: &Value) -> ProtocolError {
    let error = &chunk["error"];
    if let Some(error) = crate::error::provider_context_limit(error) {
        return error;
    }
    let error_type = error["type"].as_str();
    let message = error["message"]
        .as_str()
        .unwrap_or("Chat Completions stream error");
    match error_type {
        Some("authentication_error" | "permission_error") => ProtocolError::Auth {
            message: message.to_string(),
        },
        Some("rate_limit_error") => ProtocolError::RateLimited {
            message: message.to_string(),
        },
        Some("server_error") => ProtocolError::Upstream {
            status: 500,
            message: message.to_string(),
        },
        Some(error_type) => ProtocolError::InvalidResponse(format!("{error_type}: {message}")),
        None => ProtocolError::InvalidResponse(message.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sse::Decoder, test_support};
    use ash_core::{Content, ModelItem, ToolCall, ToolCallId};

    #[test]
    fn stream_error_is_not_treated_as_an_empty_chunk() {
        let decoded = CompletionsDecoder::default()
            .decode(r#"{"error":{"message":"invalid key","type":"authentication_error"}}"#);
        let Err(error) = decoded else {
            panic!("expected a stream error");
        };
        assert!(matches!(error, ProtocolError::Auth { .. }));
    }

    #[test]
    fn aggregates_fragmented_tool_call() {
        let mut decoder = CompletionsDecoder::default();
        decoder
            .decode(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_7","function":{"name":"bash","arguments":"{\"command\":"}}]},"finish_reason":"tool_calls"}]}"#,
            )
            .unwrap();
        let result = decoder
            .decode(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"pwd\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            )
            .unwrap();
        assert!(matches!(result, sse::DecodeResult::Continue(items) if items.is_empty()));
        let (items, stop) = decoder.finalize().unwrap();
        assert_eq!(
            items,
            vec![ModelEvent::ToolCall {
                id: ToolCallId::from_provider("call_7"),
                name: "bash".into(),
                arguments: json!({"command": "pwd"}).to_string(),
            }]
        );
        assert_eq!(stop, Some(StopReason::EndTurn));
    }

    #[test]
    fn preserves_unknown_finish_reason() {
        let mut decoder = CompletionsDecoder::default();
        decoder
            .decode(r#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#)
            .unwrap();

        assert_eq!(
            decoder.finalize().unwrap().1,
            Some(StopReason::Other("content_filter".to_string()))
        );
    }

    #[test]
    fn refusal_is_visible_and_finishes_without_a_transport_error() {
        let mut decoder = CompletionsDecoder::default();
        let result = decoder
            .decode(
                r#"{"choices":[{"delta":{"content":null,"refusal":"I cannot help with that request."},"finish_reason":"stop"}]}"#,
            )
            .unwrap();

        let sse::DecodeResult::Continue(items) = result else {
            panic!("expected the stream to continue");
        };
        assert_eq!(
            items,
            vec![ModelEvent::Text("I cannot help with that request.".into())]
        );
        assert_eq!(
            decoder.finalize().unwrap(),
            (Vec::new(), Some(StopReason::EndTurn))
        );
    }

    #[test]
    fn emits_compatible_reasoning_before_answer_text() {
        let mut decoder = CompletionsDecoder::default();
        let result = decoder
            .decode(
                r#"{"choices":[{"delta":{"reasoning_content":"inspect first","content":"done"},"finish_reason":null}]}"#,
            )
            .unwrap();
        let sse::DecodeResult::Continue(items) = result else {
            panic!("expected the stream to continue");
        };

        assert_eq!(
            items,
            vec![
                ModelEvent::Reasoning("inspect first".into()),
                ModelEvent::Text("done".into()),
            ]
        );
    }

    #[test]
    fn rejects_tool_call_delta_without_index() {
        let mut decoder = CompletionsDecoder::default();

        let result = decoder.decode(
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_7","function":{"name":"bash"}}]},"finish_reason":null}]}"#,
        );

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn rejects_completed_tool_call_without_a_name() {
        let mut decoder = CompletionsDecoder::default();

        decoder
            .decode(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_7","function":{"arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
            )
            .unwrap();
        let result = decoder.finalize();

        assert!(matches!(result, Err(ProtocolError::InvalidResponse(_))));
    }

    #[test]
    fn includes_persisted_thoughts_in_chat_completion_history() {
        let request = test_support::request(vec![
            ModelItem::Thought {
                text: "private reasoning".into(),
                elapsed_seconds: 2,
            },
            ModelItem::Text("visible answer".into()),
        ]);

        let body = build_request(request.view());

        assert_eq!(body["messages"][1]["role"], "assistant");
        assert_eq!(body["messages"][1]["content"], "visible answer");
        assert_eq!(
            body["messages"][1]["reasoning_content"],
            "private reasoning"
        );
    }

    #[test]
    fn includes_persisted_thoughts_alongside_tool_calls_in_chat_completion_history() {
        // DeepSeek requires the `reasoning_content` of a tool-calling turn to be
        // echoed back verbatim in the next request; the assistant message then
        // carries both the thought and the tool calls together.
        let request = test_support::request(vec![
            ModelItem::Thought {
                text: "step reasoning".into(),
                elapsed_seconds: 2,
            },
            ModelItem::ToolCall(ToolCall {
                id: ToolCallId::from_provider("call_1"),
                name: "bash".into(),
                arguments: serde_json::json!({"command": "pwd"}),
                result: Ok(test_support::output("", Vec::new())),
            }),
        ]);

        let body = build_request(request.view());

        let message = &body["messages"][1];
        assert_eq!(message["role"], "assistant");
        assert_eq!(message["content"], "");
        assert_eq!(message["reasoning_content"], "step reasoning");
        assert_eq!(message["tool_calls"][0]["id"], "call_1");
        assert_eq!(message["tool_calls"][0]["function"]["name"], "bash");
    }

    #[test]
    fn preserves_text_only_tool_error_wire_format() {
        let request = test_support::request(vec![test_support::tool_result(
            "call",
            Err("permission denied".into()),
        )]);

        let body = build_request(request.view());

        assert_eq!(body["messages"][2]["content"], "Error: permission denied");
    }

    #[test]
    fn sends_tool_image_after_its_chat_completion_result() {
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

        assert_eq!(body["messages"][2]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_calls"][0]["id"], "second");
        assert_eq!(body["messages"][4]["role"], "tool");
        assert_eq!(body["messages"][5]["role"], "user");
        assert!(body["messages"][5]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("second"));
        assert_eq!(
            body["messages"][5]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AQID"
        );
    }
}
