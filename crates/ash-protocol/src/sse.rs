use ash_core::{ModelEvent, ModelStream, ProtocolError, StopReason};
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::RequestBuilder;

use crate::error::normalize_error;

pub enum DecodeResult {
    Continue(Vec<ModelEvent>),
    Close(Vec<ModelEvent>),
    /// Report real usage before surfacing a terminal provider error.
    Error(Vec<ModelEvent>, ProtocolError),
}

const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;

pub trait Decoder: Send + 'static {
    fn decode(&mut self, data: &str) -> Result<DecodeResult, ProtocolError>;

    /// Consume all decoder state after EOF or a provider-specific wire close.
    fn finalize(self) -> Result<(Vec<ModelEvent>, Option<StopReason>), ProtocolError>;
}

#[derive(Default)]
struct StreamEventCounts {
    frames: usize,
    text_deltas: usize,
    reasoning_deltas: usize,
    tool_calls: usize,
    usage_reports: usize,
    stop_events: usize,
}

impl StreamEventCounts {
    fn observe(&mut self, item: &ModelEvent) {
        match item {
            ModelEvent::Text(_) => self.text_deltas += 1,
            ModelEvent::Reasoning(_) => self.reasoning_deltas += 1,
            ModelEvent::Continuation(_) => {}
            ModelEvent::ToolCall { .. } => self.tool_calls += 1,
            ModelEvent::Usage(_) => self.usage_reports += 1,
            ModelEvent::Stop(_) => self.stop_events += 1,
        }
    }
}

pub fn stream<D>(request: RequestBuilder, mut decoder: D) -> ModelStream
where
    D: Decoder,
{
    Box::pin(async_stream::try_stream! {
        let response = request
            .send()
            .await
            .map_err(|error| ProtocolError::Request(error.to_string()))?;
        let status = response.status();
        let mut source = if !status.is_success() {
            let message = read_error_body(response).await;
            Err(map_status(status, message))
        } else {
            Ok(response.bytes_stream().eventsource())
        }?;
        let mut wire_closed = false;
        let mut counts = StreamEventCounts::default();
        while let Some(event) = source.next().await {
            let event = event.map_err(|error| ProtocolError::Request(error.to_string()))?;
            counts.frames += 1;
            let result = decoder.decode(&event.data).map_err(|error| {
                tracing::warn!(event_bytes = event.data.len(), "sse decode failed");
                normalize_error(error)
            })?;
            let (items, closes_wire, error) = match result {
                DecodeResult::Continue(items) => (items, false, None),
                DecodeResult::Close(items) => (items, true, None),
                DecodeResult::Error(items, error) => (items, true, Some(error)),
            };
            tracing::debug!(closes_wire, event_bytes = event.data.len(), "sse event");
            for item in items {
                validate_nonterminal(&item)?;
                log_model_event(&item);
                counts.observe(&item);
                yield item;
            }
            if let Some(error) = error {
                Err(normalize_error(error))?;
            }
            if closes_wire {
                wire_closed = true;
                break;
            }
        }

        let (items, stop) = decoder.finalize().map_err(normalize_error)?;
        let provider_terminated = stop.is_some();
        for item in items {
            validate_nonterminal(&item)?;
            log_model_event(&item);
            counts.observe(&item);
            yield item;
        }
        let stop = stop.map(ModelEvent::Stop);
        if let Some(stop) = &stop {
            log_model_event(stop);
            counts.observe(stop);
        }

        tracing::debug!(
            frames = counts.frames,
            text_deltas = counts.text_deltas,
            reasoning_deltas = counts.reasoning_deltas,
            tool_calls = counts.tool_calls,
            usage_reports = counts.usage_reports,
            stop_events = counts.stop_events,
            provider_terminated,
            wire_closed,
            "sse stream summary"
        );
        if let Some(stop) = stop {
            yield stop;
        }
    })
}

/// Log only structural model events. Text and reasoning deltas are omitted so
/// tracing never receives model content or tool arguments.
fn log_model_event(item: &ModelEvent) {
    match item {
        ModelEvent::Text(_) | ModelEvent::Reasoning(_) | ModelEvent::Continuation(_) => {}
        ModelEvent::ToolCall { .. } => tracing::debug!("model tool call"),
        ModelEvent::Usage(usage) => tracing::debug!(?usage, "model usage"),
        ModelEvent::Stop(reason) => {
            let category = match reason {
                StopReason::EndTurn => "end_turn",
                StopReason::MaxTokens => "max_tokens",
                StopReason::Other(_) => "other",
            };
            tracing::debug!(reason = category, "model stop");
        }
    }
}

/// Only the shared stream boundary may emit the terminal `ModelEvent::Stop`.
fn validate_nonterminal(item: &ModelEvent) -> Result<(), ProtocolError> {
    if matches!(item, ModelEvent::Stop(_)) {
        return Err(ProtocolError::InvalidResponse(
            "protocol decoder emitted a stop event before finalization".into(),
        ));
    }
    Ok(())
}

async fn read_error_body(response: reqwest::Response) -> String {
    let mut body = Vec::with_capacity(MAX_ERROR_BODY_BYTES.min(1024));
    let mut source = response.bytes_stream();
    while let Some(chunk) = source.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if body.len() == MAX_ERROR_BODY_BYTES {
            break;
        }
    }
    let message = String::from_utf8_lossy(&body).trim().to_string();
    if message.is_empty() {
        "request rejected before the event stream opened".to_string()
    } else {
        message
    }
}

fn map_status(status: reqwest::StatusCode, message: String) -> ProtocolError {
    normalize_error(match status {
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            ProtocolError::Auth { message }
        }
        reqwest::StatusCode::TOO_MANY_REQUESTS => ProtocolError::RateLimited { message },
        _ => ProtocolError::Upstream {
            status: status.as_u16(),
            message,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelEvent, StopReason};
    use tokio::io::AsyncWriteExt;

    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn logs_omit_provider_payloads_without_changing_stream_results() {
        use tracing::instrument::WithSubscriber;
        use tracing::level_filters::LevelFilter;

        // With only one registered dispatch, tracing can cache `never` when an
        // uncaptured test thread registers a callsite. Register a disabled
        // dispatch first to keep the multi-dispatch path active during capture.
        let _disabled_dispatch = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .with_max_level(LevelFilter::OFF)
                .finish(),
        );

        let capture = LogCapture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .without_time()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();

        async {
            let errors = run_stream_results(
                "data: {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"SECRET_ERROR_SENTINEL\"}}\n\n",
                "/v1/messages",
                crate::anthropic::AnthropicDecoder::default(),
            )
            .await;
            assert!(matches!(errors.as_slice(), [Err(ProtocolError::Auth { message })] if message == "SECRET_ERROR_SENTINEL"));

            let events = run_completions_stream(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"SECRET_ID_SENTINEL\",\"function\":{\"name\":\"SECRET_NAME_SENTINEL\",\"arguments\":\"{}\"}}]},\"finish_reason\":\"SECRET_STOP_SENTINEL\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n",
            )
            .await;
            assert!(events.iter().any(|event| matches!(event, ModelEvent::ToolCall { id, name, arguments } if id.as_str() == "SECRET_ID_SENTINEL" && name == "SECRET_NAME_SENTINEL" && arguments == "{}")));
            assert!(events.iter().any(|event| matches!(event, ModelEvent::Stop(StopReason::Other(reason)) if reason == "SECRET_STOP_SENTINEL")));
            assert!(events.iter().any(|event| matches!(event, ModelEvent::Usage(usage) if usage.input_tokens == Some(3) && usage.output_tokens == Some(4))));

            let events = run_responses_stream(
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"SECRET_KIND_SENTINEL\"},{\"type\":\"function_call\",\"name\":\"SECRET_OUTPUT_SENTINEL\"}],\"usage\":{\"input_tokens\":5,\"output_tokens\":6}}}\n\n",
            )
            .await;
            assert!(events.iter().any(|event| matches!(event, ModelEvent::Stop(StopReason::EndTurn))));
            assert!(events.iter().any(|event| matches!(event, ModelEvent::Usage(usage) if usage.input_tokens == Some(5) && usage.output_tokens == Some(6))));
        }
        .with_subscriber(subscriber)
        .await;

        let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        for sentinel in [
            "SECRET_ERROR_SENTINEL",
            "SECRET_ID_SENTINEL",
            "SECRET_NAME_SENTINEL",
            "SECRET_STOP_SENTINEL",
            "SECRET_KIND_SENTINEL",
            "SECRET_OUTPUT_SENTINEL",
        ] {
            assert!(
                !logs.contains(sentinel),
                "sentinel leaked into logs: {logs}"
            );
        }
        for expected in [
            "sse decode failed",
            "model tool call",
            "model stop",
            "Responses completion structure",
        ] {
            assert!(logs.contains(expected), "missing log {expected}: {logs}");
        }
    }

    /// Serve a single fixed-length SSE body over a raw TCP connection (then
    /// close it) and run `sse::stream` against it with the chat-completions
    /// decoder. This exercises the real EOF path, including a truncated
    /// stream that ends without `[DONE]` or `finish_reason`.
    async fn run_completions_stream(body: &str) -> Vec<ModelEvent> {
        run_stream(
            body,
            "/v1/chat/completions",
            crate::completions::CompletionsDecoder::default(),
        )
        .await
    }

    async fn run_responses_stream(body: &str) -> Vec<ModelEvent> {
        run_stream(
            body,
            "/v1/responses",
            crate::responses::ResponsesDecoder::default(),
        )
        .await
    }

    async fn run_anthropic_stream(body: &str) -> Vec<ModelEvent> {
        run_stream(
            body,
            "/v1/messages",
            crate::anthropic::AnthropicDecoder::default(),
        )
        .await
    }

    async fn run_stream<D: Decoder>(body: &str, path: &str, decoder: D) -> Vec<ModelEvent> {
        run_stream_results(body, path, decoder)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    async fn run_stream_results<D: Decoder>(
        body: &str,
        path: &str,
        decoder: D,
    ) -> Vec<Result<ModelEvent, ProtocolError>> {
        run_http_results(reqwest::StatusCode::OK, body, path, decoder).await
    }

    async fn run_http_results<D: Decoder>(
        status: reqwest::StatusCode,
        body: &str,
        path: &str,
        decoder: D,
    ) -> Vec<Result<ModelEvent, ProtocolError>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = body.to_string();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\n\
                 Content-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let request = reqwest::Client::new()
            .post(format!("http://{addr}{path}"))
            .bearer_auth("test-key")
            .json(&serde_json::json!({"model": "test", "stream": true}));
        let mut stream = super::stream(request, decoder);
        let mut events = Vec::new();
        while let Some(item) = stream.next().await {
            events.push(item);
        }
        server.await.unwrap();
        events
    }

    #[tokio::test]
    async fn http_context_limits_require_supported_status_and_context_details() {
        for status in [400, 413, 422] {
            let body = r#"{"error":{"code":"context_length_exceeded","message":"input rejected"}}"#;
            let events = run_http_results(
                reqwest::StatusCode::from_u16(status).unwrap(),
                body,
                "/v1/chat/completions",
                crate::completions::CompletionsDecoder::default(),
            )
            .await;
            assert!(
                matches!(events.as_slice(), [Err(ProtocolError::ContextLimit { message })] if message == body)
            );
        }
        for (status, message) in [
            (413, "image payload too large"),
            (500, "maximum context length"),
        ] {
            let events = run_http_results(
                reqwest::StatusCode::from_u16(status).unwrap(),
                message,
                "/v1/chat/completions",
                crate::completions::CompletionsDecoder::default(),
            )
            .await;
            assert!(
                matches!(events.as_slice(), [Err(ProtocolError::Upstream { status: actual, message: detail })] if *actual == status && detail == message)
            );
        }
    }

    #[tokio::test]
    async fn completions_context_code_keeps_usage_before_the_typed_error() {
        let events = run_stream_results(
            "data: {\"error\":{\"type\":\"invalid_request_error\",\"code\":\"context_length_exceeded\",\"message\":\"input rejected\"},\"usage\":{\"prompt_tokens\":123,\"completion_tokens\":0}}\n\n",
            "/v1/chat/completions",
            crate::completions::CompletionsDecoder::default(),
        ).await;
        assert!(matches!(events.as_slice(), [
            Ok(ModelEvent::Usage(ash_core::ModelUsage { input_tokens: Some(123), .. })),
            Err(ProtocolError::ContextLimit { message }),
        ] if message == "input rejected"));
    }

    #[tokio::test]
    async fn responses_context_code_keeps_usage_before_the_typed_error() {
        let events = run_stream_results(
            "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"input rejected\"},\"usage\":{\"input_tokens\":123,\"output_tokens\":0}}}\n\n",
            "/v1/responses",
            crate::responses::ResponsesDecoder::default(),
        ).await;
        assert!(matches!(events.as_slice(), [
            Ok(ModelEvent::Usage(ash_core::ModelUsage { input_tokens: Some(123), .. })),
            Err(ProtocolError::ContextLimit { message }),
        ] if message == "input rejected"));
    }

    #[tokio::test]
    async fn anthropic_request_context_messages_are_normalized_at_the_stream_boundary() {
        for category in ["invalid_request_error", "request_too_large"] {
            let events = run_stream_results(
                &format!("data: {{\"type\":\"error\",\"error\":{{\"type\":\"{category}\",\"message\":\"prompt is too long\"}}}}\n\n"),
                "/v1/messages",
                crate::anthropic::AnthropicDecoder::default(),
            ).await;
            assert!(
                matches!(events.as_slice(), [Err(ProtocolError::ContextLimit { message })] if message.contains("prompt is too long"))
            );
        }
    }

    #[tokio::test]
    async fn unknown_sse_errors_are_not_reclassified_from_message_alone() {
        let events = run_stream_results(
            "data: {\"type\":\"error\",\"code\":\"unknown_error\",\"message\":\"prompt is too long\"}\n\n",
            "/v1/responses",
            crate::responses::ResponsesDecoder::default(),
        ).await;
        assert!(matches!(
            events.as_slice(),
            [Err(ProtocolError::InvalidResponse(_))]
        ));
    }

    #[tokio::test]
    async fn response_failure_yields_real_usage_before_the_terminal_error() {
        let events = run_stream_results(
            "data: {\"type\":\"response.failed\",\"response\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":3},\"error\":{\"code\":\"server_is_overloaded\",\"message\":\"busy\"}}}\n\n",
            "/v1/responses",
            crate::responses::ResponsesDecoder::default(),
        ).await;
        assert!(matches!(
            events.as_slice(),
            [
                Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(10),
                    output_tokens: Some(3),
                    ..
                })),
                Err(ProtocolError::Upstream { status: 503, .. }),
            ]
        ));
    }

    #[tokio::test]
    async fn malformed_tool_arguments_do_not_discard_valid_calls_or_stop() {
        let chunk = serde_json::json!({"choices": [{
            "delta": {"tool_calls": [
                {"index": 0, "id": "bad", "function": {"name": "read", "arguments": "{\"path\":"}},
                {"index": 1, "id": "good", "function": {"name": "read", "arguments": "{\"path\":\"DESIGN.md\"}"}}
            ]},
            "finish_reason": "tool_calls"
        }]});
        let events = run_completions_stream(&format!("data: {chunk}\n\ndata: [DONE]\n\n")).await;
        assert!(
            matches!(&events[0], ModelEvent::ToolCall { id, arguments, .. }
            if id.as_str() == "bad" && arguments == "{\"path\":")
        );
        assert!(
            matches!(&events[1], ModelEvent::ToolCall { id, arguments, .. }
            if id.as_str() == "good" && arguments == "{\"path\":\"DESIGN.md\"}")
        );
        assert_eq!(events[2], ModelEvent::Stop(StopReason::EndTurn));
    }

    #[tokio::test]
    async fn eof_without_terminal_marker_has_no_stop() {
        let events =
            run_completions_stream("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n")
                .await;
        assert_eq!(events, vec![ModelEvent::Text("hi".into())]);
    }

    #[tokio::test]
    async fn finish_reason_is_a_clean_stop() {
        let events = run_completions_stream(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
        )
        .await;
        assert_eq!(
            events,
            vec![
                ModelEvent::Text("hi".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ]
        );
    }

    #[tokio::test]
    async fn done_marker_without_finish_reason_has_no_stop() {
        let events = run_completions_stream(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
        )
        .await;
        assert_eq!(events, vec![ModelEvent::Text("hi".into())]);
    }

    #[tokio::test]
    async fn completion_usage_after_finish_reason_precedes_the_only_stop() {
        let events = run_completions_stream(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n\
             data: [DONE]\n\n",
        )
        .await;

        assert_eq!(
            events,
            vec![
                ModelEvent::Text("hi".into()),
                ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(12),
                    output_tokens: Some(3),
                    complete: true,
                    ..ash_core::ModelUsage::default()
                }),
                ModelEvent::Stop(StopReason::EndTurn),
            ]
        );
    }

    #[tokio::test]
    async fn repeated_finish_reason_with_usage_is_accepted() {
        let events = run_completions_stream(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n\
             data: [DONE]\n\n\
             data: {\"choices\":[],\"cost\":\"0\"}\n\n",
        )
        .await;

        assert_eq!(
            events,
            vec![
                ModelEvent::Text("hi".into()),
                ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(12),
                    output_tokens: Some(3),
                    complete: true,
                    ..ash_core::ModelUsage::default()
                }),
                ModelEvent::Stop(StopReason::EndTurn),
            ]
        );
    }

    #[tokio::test]
    async fn content_after_finish_reason_is_accumulated_and_last_reason_wins() {
        let events = run_completions_stream(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\" there\"},\"finish_reason\":\"length\"}]}\n\n\
             data: [DONE]\n\n",
        )
        .await;

        assert_eq!(
            events,
            vec![
                ModelEvent::Text("hi".into()),
                ModelEvent::Text(" there".into()),
                ModelEvent::Stop(StopReason::MaxTokens),
            ]
        );
    }

    #[tokio::test]
    async fn responses_done_without_completed_has_no_stop() {
        let events = run_responses_stream(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n\
             data: [DONE]\n\n",
        )
        .await;

        assert_eq!(events, vec![ModelEvent::Text("hi".into())]);
    }

    #[tokio::test]
    async fn responses_completed_produces_one_shared_stop() {
        let events = run_responses_stream(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n\
             data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
        )
        .await;

        assert_eq!(
            events,
            vec![
                ModelEvent::Text("hi".into()),
                ModelEvent::Stop(StopReason::EndTurn),
            ]
        );
    }

    #[tokio::test]
    async fn anthropic_requires_message_stop_for_clean_completion() {
        let without_message_stop = run_anthropic_stream(
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        )
        .await;
        let with_message_stop = run_anthropic_stream(
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
             data: {\"type\":\"message_stop\"}\n\n",
        )
        .await;

        assert!(without_message_stop.is_empty());
        assert_eq!(
            with_message_stop,
            vec![ModelEvent::Stop(StopReason::EndTurn)]
        );
    }

    #[tokio::test]
    async fn preserves_http_error_details_without_unbounded_body_reads() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let body = "invalid api key";
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let request = reqwest::Client::new()
            .post(format!("http://{addr}/v1/messages"))
            .bearer_auth("test-key")
            .json(&serde_json::json!({"model": "test", "stream": true}));
        let mut stream = super::stream(request, crate::anthropic::AnthropicDecoder::default());

        let error = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(
            error,
            ProtocolError::Auth { message } if message == "invalid api key"
        ));
        server.await.unwrap();
    }
}
