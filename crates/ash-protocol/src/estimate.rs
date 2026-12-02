//! Estimates the final provider JSON after adapter projection and configuration.
use ash_core::{estimate_image_tokens, image_dimensions, PromptPrefix};
use base64::Engine;
use serde_json::{Map, Value};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

/// Sampling options, model ids, cache keys and output caps are not prompt text.
/// Schemas and compatible opaque continuations are included.
#[cfg(test)]
pub(super) fn estimate_request_shape(body: &Map<String, Value>) -> usize {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let bytes = [
        "system",
        "instructions",
        "messages",
        "input",
        "tools",
        "response_format",
    ]
    .into_iter()
    .filter_map(|key| body.get(key).map(|value| (key, value)))
    .map(|(key, value)| value_bytes(value, model, !matches!(key, "tools" | "response_format")))
    .fold(0usize, usize::saturating_add)
    .saturating_add(
        ["text", "output_config"]
            .into_iter()
            .filter_map(|key| body.get(key).and_then(|config| config.get("format")))
            .map(|format| value_bytes(format, model, false))
            .fold(0usize, usize::saturating_add),
    );
    bytes.div_ceil(4)
}

/// Builds identities in provider prompt order, never matching partial wire blocks.
pub(super) fn prompt_prefix(body: &Map<String, Value>, scope: String) -> PromptPrefix {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let fingerprint = BuildHasherDefault::<DefaultHasher>::default();
    let mut blocks = Vec::new();
    for key in [
        "tools",
        "system",
        "instructions",
        "response_format",
        "text",
        "output_config",
        "messages",
        "input",
    ] {
        let value = match key {
            "text" | "output_config" => body.get(key).and_then(|config| config.get("format")),
            _ => body.get(key),
        };
        let Some(value) = value else { continue };
        let images = !matches!(key, "tools" | "response_format" | "text" | "output_config");
        if let Value::Array(values) = value {
            blocks.push((fingerprint.hash_one((key, 0u8)), 2));
            blocks.extend(values.iter().map(|value| {
                (
                    fingerprint.hash_one((key, value)),
                    value_bytes(value, model, images).saturating_add(1),
                )
            }));
        } else {
            blocks.push((
                fingerprint.hash_one((key, value)),
                value_bytes(value, model, images),
            ));
        }
    }
    PromptPrefix::new(scope, blocks)
}

fn value_bytes(value: &Value, model: &str, images: bool) -> usize {
    match value {
        Value::Object(object) => {
            if images
                && matches!(
                    object.get("type").and_then(Value::as_str),
                    Some("image" | "image_url" | "input_image")
                )
            {
                let image_url = &value["image_url"];
                let detail = value["detail"]
                    .as_str()
                    .or_else(|| image_url["detail"].as_str());
                let data = value["source"]["data"]
                    .as_str()
                    .or_else(|| image_url.as_str().and_then(data_url_payload))
                    .or_else(|| image_url["url"].as_str().and_then(data_url_payload));
                let dimensions = data
                    .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
                    .as_deref()
                    .and_then(image_dimensions);
                return estimate_image_tokens(model, dimensions, detail).saturating_mul(4);
            }
            object
                .iter()
                .map(|(key, value)| {
                    key.len().saturating_add(4).saturating_add(value_bytes(
                        value,
                        model,
                        images
                            && !matches!(
                                key.as_str(),
                                "input" | "arguments" | "parameters" | "input_schema"
                            ),
                    ))
                })
                .fold(2usize, usize::saturating_add)
        }
        Value::Array(values) => values
            .iter()
            .map(|value| value_bytes(value, model, images).saturating_add(1))
            .fold(2usize, usize::saturating_add),
        Value::String(text) => text.len().saturating_add(2),
        _ => value.to_string().len(),
    }
}

fn data_url_payload(url: &str) -> Option<&str> {
    let (header, payload) = url.split_once(',')?;
    (header.starts_with("data:image/") && header.ends_with(";base64")).then_some(payload)
}

#[cfg(test)]
mod tests {
    use super::{estimate_request_shape as estimate_object, *};

    fn estimate_request_shape(body: &Value) -> usize {
        estimate_object(body.as_object().unwrap())
    }
    use serde_json::json;
    use std::io::Cursor;

    fn encoded_image(format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(128, 64)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn prefix_tracks_whole_blocks_and_estimator_weights() {
        let body = json!({"model": "gpt-4o", "tools": [{"name": "read"}],
        "instructions": "system", "input": [
            {"role": "user", "content": "early"},
            {"role": "assistant", "content": "late"}
        ]});
        let prefix =
            |body: &Value, scope: &str| prompt_prefix(body.as_object().unwrap(), scope.into());
        let original = prefix(&body, "scope");
        assert_eq!(original.input_tokens(), estimate_request_shape(&body));
        assert_eq!(original.shared_tokens(&original), original.input_tokens());
        let mut appended = body.clone();
        appended["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role": "user", "content": "new"}));
        assert_eq!(
            original.shared_tokens(&prefix(&appended, "scope")),
            original.input_tokens()
        );
        let mut early = body.clone();
        early["input"][0]["content"] = json!("changed");
        let mut late = body.clone();
        late["input"][1]["content"] = json!("changed");
        let early_shared = original.shared_tokens(&prefix(&early, "scope"));
        let late_shared = original.shared_tokens(&prefix(&late, "scope"));
        assert!(early_shared < late_shared && late_shared < original.input_tokens());
        assert_eq!(original.shared_tokens(&prefix(&body, "other scope")), 0);
    }

    #[test]
    fn prefix_counts_empty_arrays_and_saturates_total_weight() {
        let body = json!({"input": [], "tools": []});
        let prefix = prompt_prefix(body.as_object().unwrap(), "scope".into());
        assert_eq!(prefix.input_tokens(), estimate_request_shape(&body));
        assert_eq!(prefix.input_tokens(), 1);
        assert_eq!(
            PromptPrefix::new("scope".into(), vec![(1, usize::MAX), (2, 2)]).input_tokens(),
            usize::MAX.div_ceil(4)
        );
    }

    #[test]
    fn equal_dimensions_ignore_encoding_and_payload_size() {
        let png = encoded_image(image::ImageFormat::Png);
        let mut jpeg = encoded_image(image::ImageFormat::Jpeg);
        jpeg.extend(vec![0; 100_000]);
        let shape = |data: &[u8]| {
            json!({"model": "claude-sonnet-4-5", "messages": [{"role": "user", "content": [{
                "type": "image", "source": {"type": "base64", "media_type": "image/png",
                "data": base64::engine::general_purpose::STANDARD.encode(data)}
            }]}]})
        };
        assert_eq!(
            estimate_request_shape(&shape(&png)),
            estimate_request_shape(&shape(&jpeg))
        );
    }

    #[test]
    fn openai_and_anthropic_image_envelopes_share_the_visual_policy() {
        let bytes = encoded_image(image::ImageFormat::Png);
        let base64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let anthropic = json!({"type": "image", "source": {"data": base64}});
        let completions = json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{base64}")}});
        let responses =
            json!({"type": "input_image", "image_url": format!("data:image/png;base64,{base64}")});
        assert_eq!(
            [anthropic, completions, responses].map(|block| value_bytes(&block, "unknown", true)),
            [44, 44, 44]
        );
    }

    #[test]
    fn unknown_dimensions_are_fixed_per_image_and_never_base64_text() {
        let shape = |data: String| json!({"model": "unknown", "input": [{"type": "input_image", "image_url": format!("data:image/png;base64,{data}")} ]});
        assert_eq!(
            estimate_request_shape(&shape("YQ==".into())),
            estimate_request_shape(&shape("YQ==".repeat(100_000)))
        );
    }

    #[test]
    fn non_visible_controls_do_not_change_input_estimates() {
        let body = json!({"model": "test", "messages": [{"role": "user", "content": "hello"}],
            "tools": [{"name": "read", "parameters": {"type": "object"}}]});
        let mut configured = body.clone();
        configured["max_tokens"] = json!(100_000);
        configured["temperature"] = json!(0.9);
        configured["prompt_cache_key"] = json!("not prompt text".repeat(100));
        assert_eq!(
            estimate_request_shape(&body),
            estimate_request_shape(&configured)
        );
        configured["tools"][0]["description"] = json!("visible schema description".repeat(10));
        assert!(estimate_request_shape(&configured) > estimate_request_shape(&body));
    }

    #[test]
    fn image_detail_is_read_from_each_protocol_envelope() {
        let base64 = base64::engine::general_purpose::STANDARD
            .encode(encoded_image(image::ImageFormat::Png));
        for (detail, expected) in [("low", 85), ("high", 255), ("auto", 255)] {
            let anthropic = json!({"type": "image", "source": {"data": base64}, "detail": detail});
            let completions = json!({"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{base64}"), "detail": detail}});
            let responses = json!({"type": "input_image", "image_url": format!("data:image/png;base64,{base64}"), "detail": detail});
            assert_eq!(
                [anthropic, completions, responses]
                    .map(|block| value_bytes(&block, "gpt-4o", true)),
                [expected * 4; 3]
            );
        }
    }

    #[test]
    fn anthropic_output_effort_does_not_change_schema_input_estimates() {
        let mut body = json!({"model": "claude-sonnet-4-5", "output_config": {
            "format": {"type": "json_schema", "schema": {"type": "object"}},
            "effort": "low"
        }});
        let before = estimate_request_shape(&body);
        body["output_config"]["effort"] = json!("high");
        assert_eq!(estimate_request_shape(&body), before);
    }

    #[test]
    fn schema_examples_and_tool_arguments_are_text_not_visual_content() {
        let small = json!({"type": "image", "source": {"data": ""}});
        let large = json!({"type": "image", "source": {"data": "x".repeat(1000)}});
        for wrap in [
            (|value| json!({"tools": [{"examples": [value]}]})) as fn(Value) -> Value,
            |value| json!({"messages": [{"content": [{"type": "tool_use", "input": value}]}]}),
            |value| json!({"messages": [{"tool_calls": [{"arguments": value}]}]}),
            |value| json!({"response_format": {"json_schema": value}}),
            |value| json!({"text": {"format": value}}),
            |value| json!({"output_config": {"format": value}}),
        ] {
            assert!(
                estimate_request_shape(&wrap(large.clone()))
                    > estimate_request_shape(&wrap(small.clone()))
            );
        }
    }
}
