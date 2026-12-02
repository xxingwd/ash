use super::*;
use crate::estimate::estimate_request_shape;
use crate::sse::Decoder;
use ash_core::{Input, ModelContext, ModelUsage, ToolOutput};

fn adapter(protocol: Protocol, options: Value) -> HttpAdapter {
    HttpAdapter {
        config: ProviderConfig {
            protocol,
            api_key: secrecy::SecretString::from("test-key"),
            base_url: None,
            endpoint: None,
            model_config: ModelConfig::from_options(options.as_object().unwrap().clone()).unwrap(),
        },
        client: reqwest::Client::new(),
    }
}

#[test]
fn prepared_prefix_matches_estimate_and_rejects_scope_changes() {
    for protocol in [
        Protocol::AnthropicMessages,
        Protocol::Completions,
        Protocol::Responses,
    ] {
        let client = adapter(protocol, json!({}));
        let request = test_support::request(vec![]);
        let prepared = client.prepare(request.clone()).unwrap();
        let prefix = prepared.prompt_prefix().unwrap();
        assert_eq!(prefix.input_tokens(), prepared.estimated_tokens().unwrap());
        let identical = client.prepare(request.clone()).unwrap();
        assert_eq!(
            prefix.shared_tokens(identical.prompt_prefix().unwrap()),
            prefix.input_tokens()
        );
        let mut changed = request;
        changed.model = ash_core::ModelId::new("another-model");
        let changed = client.prepare(changed).unwrap();
        assert_eq!(prefix.shared_tokens(changed.prompt_prefix().unwrap()), 0);
    }
}

#[test]
fn prepared_prefix_matches_independent_estimator_for_provider_images_and_formats() {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(128, 64)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let schema = json!({"type": "object", "properties": {"image": {
        "type": "image", "source": {"data": "example text, not a visual image"}
    }}});
    for (protocol, options, field) in [
        (
            Protocol::AnthropicMessages,
            json!({"output_config": {"format": {"type": "json_schema", "schema": schema}}}),
            "output_config",
        ),
        (
            Protocol::Completions,
            json!({"response_format": {"type": "json_schema", "json_schema": {"name": "answer", "schema": schema}}}),
            "response_format",
        ),
        (
            Protocol::Responses,
            json!({"text": {"format": {"type": "json_schema", "name": "answer", "schema": schema}}}),
            "text",
        ),
    ] {
        let adapter = adapter(protocol, options);
        for data in [png.get_ref().clone(), vec![1, 2, 3]] {
            let mut request = test_support::request(vec![]);
            request.system = Some("system instruction".into());
            request.context = ModelContext::default().with_current(
                Input {
                    content: vec![
                        Content::Text("question".into()),
                        Content::Image {
                            media_type: "image/png".into(),
                            data: data.into(),
                        },
                    ],
                },
                vec![],
            );
            let body = adapter.body(request.view());
            assert!(body.contains_key(field), "{protocol}");
            let prepared = adapter.prepare(request).unwrap();
            let expected = estimate_request_shape(&body);
            assert_eq!(prepared.estimated_tokens(), Some(expected), "{protocol}");
            assert_eq!(
                prepared.prompt_prefix().unwrap().input_tokens(),
                expected,
                "{protocol}"
            );
        }
    }
}

#[test]
fn provider_request_body_and_budget_key_use_the_same_native_options() {
    let mut request = test_support::request(vec![]);
    request.max_tokens = Some(123);
    for (protocol, path, options, expected, reserve) in [
        (
            Protocol::AnthropicMessages,
            "api.anthropic.com/v1/messages",
            json!({"max_tokens": null, "temperature": 0.25}),
            json!({"model": "test", "messages": [{"role": "user", "content": [{"type": "text", "text": "question"}]}], "stream": true, "max_tokens": null, "cache_control": {"type": "ephemeral"}, "temperature": 0.25}),
            None,
        ),
        (
            Protocol::Completions,
            "api.openai.com/v1/chat/completions",
            json!({"max_tokens": 456, "temperature": 0.25}),
            json!({"model": "test", "messages": [{"role": "user", "content": "question"}], "stream": true, "stream_options": {"include_usage": true}, "max_tokens": 456, "temperature": 0.25}),
            Some(456),
        ),
        (
            Protocol::Responses,
            "api.openai.com/v1/responses",
            json!({"temperature": 0.25}),
            json!({"model": "test", "input": [{"role": "user", "content": "question"}], "stream": true, "max_output_tokens": 123, "temperature": 0.25}),
            Some(123),
        ),
    ] {
        let (builder, estimate, key, _) =
            adapter(protocol, options).request(request.view()).unwrap();
        let wire = builder.build().unwrap();
        let body = wire.body().unwrap().as_bytes().unwrap();
        assert_eq!(body, serde_json::to_vec(&expected).unwrap(), "{protocol}");
        assert_eq!(estimate.output_reserve, reserve, "{protocol}");
        assert_eq!(estimate.payload_bytes, Some(body.len()), "{protocol}");
        let mut settings = expected;
        let settings = settings.as_object_mut().unwrap();
        settings.remove(if protocol == Protocol::Responses {
            "input"
        } else {
            "messages"
        });
        assert_eq!(
            key,
            format!(
                "{protocol}:https://{path}:{}",
                serde_json::to_string(settings).unwrap()
            )
        );
    }
}

#[test]
fn route_output_reserve_matches_default_prepared_metadata() {
    for (protocol, options, expected) in [
        (Protocol::AnthropicMessages, json!({}), Some(8192)),
        (
            Protocol::AnthropicMessages,
            json!({"max_tokens": 2048}),
            Some(2048),
        ),
        (
            Protocol::AnthropicMessages,
            json!({"max_tokens": null}),
            None,
        ),
        (Protocol::Completions, json!({}), None),
        (
            Protocol::Completions,
            json!({"max_tokens": 1024}),
            Some(1024),
        ),
        (
            Protocol::Completions,
            json!({"max_completion_tokens": 2048}),
            Some(2048),
        ),
        (
            Protocol::Completions,
            json!({"max_tokens": 1024, "max_completion_tokens": 2048}),
            Some(2048),
        ),
        (
            Protocol::Completions,
            json!({"max_tokens": 1024, "max_completion_tokens": null}),
            None,
        ),
        (Protocol::Responses, json!({}), None),
        (
            Protocol::Responses,
            json!({"max_output_tokens": 2048}),
            Some(2048),
        ),
        (Protocol::Responses, json!({"max_tokens": 1024}), None),
    ] {
        let adapter = adapter(protocol, options);
        let prepared = adapter.prepare(test_support::request(vec![])).unwrap();
        assert_eq!(adapter.output_reserve(), expected, "{protocol}");
        assert_eq!(
            prepared.estimate().unwrap().output_reserve,
            adapter.output_reserve(),
            "{protocol}"
        );
    }
}

#[test]
fn per_request_output_caps_are_independent_of_route_defaults() {
    let mut request = test_support::request(vec![]);
    request.max_tokens = Some(123);
    for protocol in [
        Protocol::AnthropicMessages,
        Protocol::Completions,
        Protocol::Responses,
    ] {
        let adapter = adapter(protocol, json!({}));
        assert_eq!(
            adapter
                .prepare(request.clone())
                .unwrap()
                .estimate()
                .unwrap()
                .output_reserve,
            Some(123)
        );
        assert_ne!(adapter.output_reserve(), Some(123));
    }
}

#[test]
fn prepared_metadata_separates_final_output_reserve_transport_and_input() {
    let mut request = test_support::request(vec![]);
    request.max_tokens = Some(10);
    for (protocol, field) in [
        (Protocol::AnthropicMessages, "max_tokens"),
        (Protocol::Completions, "max_completion_tokens"),
        (Protocol::Responses, "max_output_tokens"),
    ] {
        let adapter = adapter(protocol, json!({field: 2048}));
        let body = adapter.body(request.view());
        let prepared = adapter.prepare(request.clone()).unwrap();
        let estimate = prepared.estimate().unwrap();
        assert_eq!(estimate.version, ash_core::REQUEST_ESTIMATE_VERSION);
        assert_eq!(estimate.version, 3);
        assert_eq!(estimate.input_tokens, estimate_request_shape(&body));
        assert_eq!(estimate.output_reserve, Some(2048));
        assert_eq!(
            estimate.payload_bytes,
            Some(serde_json::to_vec(&body).unwrap().len())
        );
        assert!(prepared.budget_key().unwrap().contains(field));
    }
}

// Inspect the serialized builder used by prepare(), not an independently rebuilt projection.
fn wire_request(
    adapter: &HttpAdapter,
    request: &ModelRequest,
) -> (Value, ash_core::RequestEstimate) {
    let (builder, estimate, _, _) = adapter.request(request.view()).unwrap();
    let wire = builder.build().unwrap();
    let bytes = wire.body().unwrap().as_bytes().unwrap();
    assert_eq!(estimate.payload_bytes, Some(bytes.len()));
    (serde_json::from_slice(bytes).unwrap(), estimate)
}

#[test]
fn completions_summary_caps_use_one_native_field_and_charge_the_final_wire_cap() {
    for (options, field, expected) in [
        (json!({}), "max_completion_tokens", 4096),
        (
            json!({"max_completion_tokens": 16384}),
            "max_completion_tokens",
            16384,
        ),
        (json!({"max_tokens": 2048}), "max_tokens", 2048),
    ] {
        let adapter = adapter(Protocol::Completions, options);
        let mut request = test_support::request(vec![]);
        request.model = ash_core::ModelId::new(if field == "max_tokens" {
            "legacy-compatible"
        } else {
            "o3"
        });
        request.max_tokens = Some(4096);
        let (wire, estimate) = wire_request(&adapter, &request);
        assert_eq!(wire[field], expected);
        let other = if field == "max_tokens" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        assert!(
            wire.get(other).is_none(),
            "unexpected competing cap: {wire}"
        );
        assert_eq!(estimate.output_reserve, Some(expected));
        assert_eq!(adapter.prepare(request).unwrap().estimate(), Some(estimate));
        assert_eq!(
            estimate.input_budget(32000),
            32000 - expected as usize - 320
        );
    }
}

#[test]
fn explicit_null_completions_caps_remain_unknown_without_a_synthetic_competing_field() {
    for field in ["max_tokens", "max_completion_tokens"] {
        let adapter = adapter(Protocol::Completions, json!({field: null}));
        let mut request = test_support::request(vec![]);
        request.max_tokens = Some(4096);
        let (wire, estimate) = wire_request(&adapter, &request);
        assert_eq!(wire.get(field), Some(&Value::Null));
        let other = if field == "max_tokens" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        assert!(wire.get(other).is_none());
        assert_eq!(estimate.output_reserve, None);
    }
}

#[test]
fn explicit_conflicting_native_completions_caps_are_preserved_not_silently_rewritten() {
    let adapter = adapter(
        Protocol::Completions,
        json!({"max_tokens": 1024, "max_completion_tokens": 2048}),
    );
    let mut request = test_support::request(vec![]);
    request.max_tokens = Some(4096);
    let (wire, estimate) = wire_request(&adapter, &request);
    assert_eq!(wire["max_tokens"], 1024);
    assert_eq!(wire["max_completion_tokens"], 2048);
    assert_eq!(estimate.output_reserve, Some(2048));
}

#[test]
fn anthropic_summary_caps_preserve_valid_manual_thinking_and_charge_the_ordinary_cap() {
    let adapter = adapter(
        Protocol::AnthropicMessages,
        json!({"thinking": {"type": "enabled", "budget_tokens": 4096}}),
    );
    let mut request = test_support::request(vec![]);
    let (ordinary, ordinary_estimate) = wire_request(&adapter, &request);
    assert_eq!(ordinary["max_tokens"], 8192);
    assert_eq!(ordinary_estimate.output_reserve, Some(8192));
    for preferred_cap in [1, 1024, 4096, 4097] {
        request.max_tokens = Some(preferred_cap);
        let (wire, estimate) = wire_request(&adapter, &request);
        let expected = if preferred_cap <= 4096 {
            8192
        } else {
            preferred_cap
        };
        assert_eq!(wire["thinking"], ordinary["thinking"]);
        assert_eq!(wire["max_tokens"], expected);
        assert_eq!(estimate.output_reserve, Some(expected));
        assert_eq!(
            adapter.prepare(request.clone()).unwrap().estimate(),
            Some(estimate)
        );
        assert_eq!(
            estimate.input_budget(32000),
            32000 - expected as usize - 320
        );
    }
}

#[test]
fn anthropic_native_cap_and_non_manual_thinking_are_not_rewritten() {
    for (options, expected) in [
        (
            json!({"max_tokens": 16000, "thinking": {"type": "enabled", "budget_tokens": 10000}}),
            16000,
        ),
        (json!({"thinking": {"type": "adaptive"}}), 4096),
        (json!({"thinking": {"type": "disabled"}}), 4096),
        // An invalid ordinary route is not rescued by inventing a larger output cap.
        (
            json!({"thinking": {"type": "enabled", "budget_tokens": 8192}}),
            4096,
        ),
    ] {
        let adapter = adapter(Protocol::AnthropicMessages, options.clone());
        let mut request = test_support::request(vec![]);
        request.max_tokens = Some(4096);
        let (wire, estimate) = wire_request(&adapter, &request);
        assert_eq!(wire["max_tokens"], expected);
        assert_eq!(wire["thinking"], options["thinking"]);
        assert_eq!(estimate.output_reserve, Some(expected));
    }
}

#[test]
fn anthropic_structured_output_schema_increases_prepared_input_estimates() {
    let request = test_support::request(vec![]);
    let plain = adapter(Protocol::AnthropicMessages, json!({}))
        .prepare(request.clone())
        .unwrap()
        .estimate()
        .unwrap();
    let mut options = json!({"output_config": {"format": {
        "type": "json_schema",
        "schema": {
            "type": "object",
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"],
            "additionalProperties": false
        }
    }}});
    let short = adapter(Protocol::AnthropicMessages, options.clone())
        .prepare(request.clone())
        .unwrap()
        .estimate()
        .unwrap();
    options["output_config"]["format"]["schema"]["properties"]["answer"]["description"] =
        json!("field description ".repeat(3000));
    let large = adapter(Protocol::AnthropicMessages, options)
        .prepare(request)
        .unwrap()
        .estimate()
        .unwrap();

    assert!(short.input_tokens > plain.input_tokens);
    assert!(large.input_tokens > short.input_tokens + 10_000);
    assert!(large.payload_bytes > short.payload_bytes);
    assert_eq!(large.output_reserve, plain.output_reserve);
}

#[test]
fn budget_identity_tracks_final_configuration_but_not_appended_messages() {
    let request = test_support::request(vec![]);
    let original = adapter(Protocol::Completions, json!({"temperature": 0.2}));
    let changed = adapter(Protocol::Completions, json!({"temperature": 0.9}));
    let before = original.prepare(request.clone()).unwrap();
    let mut appended = request.clone();
    appended
        .context
        .append_current([Arc::new(ModelItem::Text("answer".into()))])
        .unwrap();
    assert_eq!(
        before.budget_key(),
        original.prepare(appended).unwrap().budget_key()
    );
    assert_ne!(
        before.budget_key(),
        changed.prepare(request).unwrap().budget_key()
    );
}

#[test]
fn user_tool_attachment_and_child_message_images_ignore_encoded_size() {
    let image = |size| Content::Image {
        media_type: "image/png".into(),
        data: vec![0; size].into(),
    };
    let request = |size| {
        let mut request = test_support::request(vec![
            test_support::tool_result(
                "read",
                Ok(ToolOutput {
                    text: "tool output".into(),
                    attachments: vec![image(size)],
                    ..ToolOutput::default()
                }),
            ),
            ModelItem::Input(Arc::new(Input {
                content: vec![image(size)],
            })),
        ]);
        request.context = ModelContext::default().with_current(
            Input {
                content: vec![image(size)],
            },
            request.context.current().unwrap().1.to_vec(),
        );
        request
    };
    let small = request(10);
    let large = request(100_000);
    for protocol in [
        Protocol::AnthropicMessages,
        Protocol::Completions,
        Protocol::Responses,
    ] {
        let adapter = adapter(protocol, json!({}));
        let small = adapter.prepare(small.clone()).unwrap().estimate().unwrap();
        let large = adapter.prepare(large.clone()).unwrap().estimate().unwrap();
        assert_eq!(small.input_tokens, large.input_tokens);
        assert!(large.input_tokens >= 1600 * 3);
        assert!(large.payload_bytes > small.payload_bytes);
    }
}

#[test]
fn anthropic_usage_is_partial_until_message_stop() {
    let mut decoder = anthropic::AnthropicDecoder::default();
    let start = decoder.decode(r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":0,"cache_read_input_tokens":20,"cache_creation_input_tokens":30}}}"#).unwrap();
    assert!(matches!(start, sse::DecodeResult::Continue(items)
        if matches!(items.as_slice(), [ModelEvent::Usage(ModelUsage { input_tokens: Some(60), output_tokens: Some(0), complete: false, .. })])));
    decoder.decode(r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#).unwrap();
    let end = decoder.decode(r#"{"type":"message_stop"}"#).unwrap();
    assert!(matches!(end, sse::DecodeResult::Close(items)
        if matches!(items.as_slice(), [ModelEvent::Usage(ModelUsage { input_tokens: Some(60), output_tokens: Some(5), complete: true, .. })])));
}

#[test]
fn responses_failure_keeps_reported_usage_before_the_error() {
    let event = responses::ResponsesDecoder::default().decode(r#"{"type":"response.failed","response":{"usage":{"input_tokens":0,"output_tokens":8,"input_tokens_details":{"cached_tokens":0}},"error":{"code":"server_is_overloaded","message":"busy"}}}"#).unwrap();
    assert!(
        matches!(event, sse::DecodeResult::Error(items, ash_core::ProtocolError::Upstream { .. })
        if matches!(items.as_slice(), [ModelEvent::Usage(ModelUsage { input_tokens: Some(0), output_tokens: Some(8), cache_read_tokens: Some(0), .. })]))
    );
}

#[test]
fn completions_failure_keeps_reported_usage_before_the_error() {
    let event = completions::CompletionsDecoder::default().decode(r#"{"error":{"type":"server_error","message":"busy"},"usage":{"prompt_tokens":10,"completion_tokens":3}}"#).unwrap();
    assert!(
        matches!(event, sse::DecodeResult::Error(items, ash_core::ProtocolError::Upstream { .. })
        if matches!(items.as_slice(), [ModelEvent::Usage(ModelUsage { input_tokens: Some(10), output_tokens: Some(3), .. })]))
    );
}
