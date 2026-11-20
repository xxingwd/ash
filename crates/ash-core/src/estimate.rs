//! Coarse input estimates, not billing counts or tokenizers. Image bytes are
//! transport data: only image dimensions/detail contribute to visual tokens.
use std::io::Cursor;

use serde::{Deserialize, Serialize};

use crate::{Content, ModelItem, ModelRequestRef};

/// Version 3 includes Anthropic structured-output schemas in protocol input estimates.
pub const REQUEST_ESTIMATE_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEstimate {
    pub input_tokens: usize,
    /// Final protocol/configuration output cap, not part of input occupancy.
    pub output_reserve: Option<u32>,
    /// Serialized transport size; absent when there is no wire payload.
    pub payload_bytes: Option<usize>,
    pub version: u32,
}

/// Read positive image dimensions without decoding the pixel buffer.
#[must_use]
pub fn image_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
        .filter(|(width, height)| *width > 0 && *height > 0)
}

/// Known families use their documented resize/patch rules. Other models use a
/// dimension-based approximation (Anthropic-like 1568px / 1.15MP bound), and
/// unknown dimensions use the known family's upper bound, or 1600 tokens for
/// other models. Neither fallback depends on file size. Known OpenAI sizing
/// follows <https://developers.openai.com/api/docs/guides/images-vision>.
#[must_use]
pub fn estimate_image_tokens(
    model: &str,
    dimensions: Option<(u32, u32)>,
    detail: Option<&str>,
) -> usize {
    let model = model.rsplit('/').next().unwrap_or(model);
    let tile_cost = if model.starts_with("gpt-4o-mini") {
        Some((2833usize, 5667usize))
    } else if model.starts_with("gpt-4o")
        || (model.starts_with("gpt-4.1")
            && !model.starts_with("gpt-4.1-mini")
            && !model.starts_with("gpt-4.1-nano"))
        || model.starts_with("gpt-4-turbo")
    {
        Some((85, 170))
    } else {
        None
    };
    if let Some((base, _)) = tile_cost.filter(|_| detail == Some("low")) {
        return base;
    }
    let patch_rule: Option<(f64, f64, Option<f64>)> = if model.starts_with("gpt-4.1-mini") {
        Some((1.62, 6144.0, Some(2048.0)))
    } else if model.starts_with("gpt-4.1-nano") {
        Some((2.46, 1536.0, None))
    } else if model.starts_with("o4-mini") {
        Some((1.72, 1536.0, None))
    } else {
        None
    };
    let Some((width, height)) = dimensions.filter(|(width, height)| *width > 0 && *height > 0)
    else {
        return if let Some((base, tile)) = tile_cost {
            base + tile * 8
        } else if let Some((multiplier, budget, max_dimension)) = patch_rule {
            let max_patches = max_dimension.map_or(budget, |side| (side / 32.0).ceil().powi(2));
            (budget.min(max_patches) * multiplier).ceil() as usize
        } else {
            1600
        };
    };
    let (width, height) = (f64::from(width), f64::from(height));
    if let Some((base, tile)) = tile_cost {
        let fit = (2048.0 / width.max(height)).min(1.0);
        let (width, height) = (width * fit, height * fit);
        let scale = (768.0 / width.min(height)).min(1.0);
        let (width, height) = (
            (width * scale).floor().max(1.0),
            (height * scale).floor().max(1.0),
        );
        let tiles = (width / 512.0).ceil() as usize * (height / 512.0).ceil() as usize;
        return base.saturating_add(tile.saturating_mul(tiles));
    }
    if let Some((multiplier, budget, max_dimension)) = patch_rule {
        let scale = max_dimension.map_or(1.0, |side| (side / width.max(height)).min(1.0));
        let (width, height) = (
            (width * scale).floor().max(1.0),
            (height * scale).floor().max(1.0),
        );
        let patches = |width: f64, height: f64| (width / 32.0).ceil() * (height / 32.0).ceil();
        let count = patches(width, height);
        let count = if count <= budget {
            count
        } else {
            let scale = (budget * 32.0 * 32.0 / (width * height)).sqrt();
            let (width, height) = (width * scale, height * scale);
            let adjust = ((width / 32.0).floor().max(1.0) * 32.0 / width)
                .min((height / 32.0).floor().max(1.0) * 32.0 / height);
            patches(
                (width * adjust).floor().max(1.0),
                (height * adjust).floor().max(1.0),
            )
            .min(budget)
        };
        return (count * multiplier).ceil() as usize;
    }
    let scale = (1568.0 / width.max(height))
        .min((1_150_000.0 / (width * height)).sqrt())
        .min(1.0);
    (width * height * scale * scale / 750.0).ceil() as usize
}

fn content_tokens(contents: &[Content], model: &str) -> usize {
    contents
        .iter()
        .map(|content| match content {
            Content::Text(text) => text.len().div_ceil(4),
            Content::Image { data, .. } => {
                estimate_image_tokens(model, image_dimensions(data), None)
            }
        })
        .fold(0usize, usize::saturating_add)
}

/// Shared fallback for clients without a final protocol envelope. It estimates
/// the neutral visible projection using the same image policy. Compatible opaque
/// data is serialized JSON text, without interpreting protocol fields. Other-model
/// opaque data is excluded, and signed reasoning is not also counted as text.
#[must_use]
pub fn estimate_request_tokens(request: ModelRequestRef<'_>) -> usize {
    let model = request.model.as_str();
    let fixed = request
        .system
        .map_or(0, |text| text.len().div_ceil(4))
        .saturating_add(
            request
                .context
                .summary()
                .map_or(0, |text| text.len().div_ceil(4)),
        )
        .saturating_add(
            request
                .tools
                .iter()
                .map(|tool| {
                    (tool.name.len()
                        + tool.description.len()
                        + tool.parameters_schema.to_string().len())
                    .div_ceil(4)
                })
                .sum::<usize>(),
        );
    request
        .context
        .history()
        .iter()
        .map(|(input, items)| (input.as_ref(), items.as_slice()))
        .chain(request.context.current())
        .map(|(input, items)| {
            let has_reasoning = items.iter().any(
                |item| matches!(item.as_ref(), ModelItem::Continuation(data) if data.model == model),
            );
            items
                .iter()
                .map(|item| match item.as_ref() {
                    ModelItem::Input(input) => content_tokens(&input.content, model).saturating_add(8),
                    ModelItem::Context(update) => {
                        content_tokens(&update.model_input().content, model).saturating_add(8)
                    }
                    ModelItem::Text(text) => text.len().div_ceil(4).saturating_add(4),
                    ModelItem::Thought { text, .. } if !has_reasoning => text.len().div_ceil(4),
                    ModelItem::Continuation(data) if data.model == model => {
                        data.data.to_string().len().div_ceil(4)
                    }
                    ModelItem::ToolCall(call) => {
                        let output = match &call.result {
                            Ok(output) => content_tokens(&output.model_input().content, model),
                            Err(error) => error.len().div_ceil(4),
                        };
                        (call.name.len()
                            + call.id.as_str().len()
                            + call.arguments.to_string().len())
                        .div_ceil(4)
                        .saturating_add(output)
                        .saturating_add(16)
                    }
                    _ => 0,
                })
                .fold(
                    content_tokens(&input.content, model).saturating_add(8),
                    usize::saturating_add,
                )
        })
        .fold(fixed, usize::saturating_add)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Input, ModelContext, ModelId, ModelRequest};
    use serde_json::json;
    use std::sync::Arc;

    fn encoded_image(format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(128, 64)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn image_dimensions_ignore_encoding_and_trailing_metadata() {
        let png = encoded_image(image::ImageFormat::Png);
        let mut jpeg = encoded_image(image::ImageFormat::Jpeg);
        jpeg.extend(vec![0; 100_000]);
        assert_eq!(
            [image_dimensions(&png), image_dimensions(&jpeg)],
            [Some((128, 64)); 2]
        );
    }

    #[test]
    fn low_detail_and_known_resize_rules_are_applied() {
        assert_eq!(
            [
                estimate_image_tokens("claude-sonnet-4", Some((1000, 1000)), None),
                estimate_image_tokens("gpt-4o", Some((1024, 1024)), Some("high")),
                estimate_image_tokens("gpt-4o", Some((4096, 2048)), None),
                estimate_image_tokens("gpt-4o", Some((4096, 2048)), Some("low")),
                estimate_image_tokens("gpt-4o", Some((512, 512)), None),
                estimate_image_tokens("gpt-4.1-mini", Some((32, 32)), None),
            ],
            [1334, 765, 1105, 85, 255, 2]
        );
    }

    #[test]
    fn tile_resize_rounds_down_before_counting_tiles() {
        assert_eq!(
            ["gpt-4o", "gpt-4o-mini"]
                .map(|model| { estimate_image_tokens(model, Some((1366, 1024)), Some("high")) }),
            [765, 25501]
        );
    }

    #[test]
    fn mini_uses_2048_pixel_limit_instead_of_legacy_1536_patch_limit() {
        assert_eq!(
            [(2048, 2048), (4096, 4096), (4096, 2048), (4097, 2049)]
                .map(|size| { estimate_image_tokens("gpt-4.1-mini-2025-04-14", Some(size), None) }),
            [6636, 6636, 3318, 3318]
        );
    }

    #[test]
    fn patch_coverage_rounds_up_at_32_pixel_boundaries() {
        assert_eq!(
            [(32, 32), (33, 32), (33, 33)]
                .map(|size| { estimate_image_tokens("gpt-4.1-mini", Some(size), None) }),
            [2, 4, 7]
        );
    }

    #[test]
    fn legacy_patch_models_stay_positive_and_within_their_patch_budget() {
        for (model, upper_bound) in [("gpt-4.1-nano", 3779), ("o4-mini", 2642)] {
            for dimensions in [(2048, 2048), (1800, 2400), (u32::MAX, 1), (1, u32::MAX)] {
                let estimate = estimate_image_tokens(model, Some(dimensions), None);
                assert!(
                    (1..=upper_bound).contains(&estimate),
                    "{model} {dimensions:?}: {estimate}"
                );
            }
        }
        assert_eq!(
            estimate_image_tokens("o4-mini", Some((1800, 2400)), None),
            2498
        );
    }

    #[test]
    fn unknown_dimensions_use_family_bounds_and_zero_dimensions_are_unknown() {
        for (model, expected) in [
            ("unknown", 1600),
            ("gpt-4o", 1445),
            ("gpt-4o-mini", 48169),
            ("gpt-4.1-mini", 6636),
            ("gpt-4.1-nano", 3779),
            ("o4-mini", 2642),
        ] {
            assert_eq!(
                [None, Some((0, 10)), Some((10, 0))]
                    .map(|size| { estimate_image_tokens(model, size, None) }),
                [expected; 3],
                "{model}"
            );
        }
    }

    #[test]
    fn image_estimates_are_symmetric_and_detail_policy_is_family_specific() {
        for model in [
            "unknown",
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4.1-mini",
            "gpt-4.1-nano",
            "o4-mini",
        ] {
            for detail in [None, Some("auto"), Some("high"), Some("low")] {
                assert_eq!(
                    estimate_image_tokens(model, Some((1366, 1024)), detail),
                    estimate_image_tokens(model, Some((1024, 1366)), detail),
                    "{model} {detail:?}"
                );
            }
            let high = estimate_image_tokens(model, Some((2048, 2048)), Some("high"));
            assert_eq!(estimate_image_tokens(model, Some((2048, 2048)), None), high);
            assert_eq!(
                estimate_image_tokens(model, Some((2048, 2048)), Some("auto")),
                high
            );
            if !matches!(model, "gpt-4o" | "gpt-4o-mini") {
                assert_eq!(
                    estimate_image_tokens(model, Some((2048, 2048)), Some("low")),
                    high
                );
            }
        }
        assert_eq!(estimate_image_tokens("gpt-4o", None, Some("low")), 85);
        assert_eq!(
            estimate_image_tokens("gpt-4o-mini", None, Some("low")),
            2833
        );
    }

    #[test]
    fn neutral_continuations_are_generic_json_and_do_not_duplicate_thoughts() {
        let continuation = crate::Continuation {
            protocol: "opaque".into(),
            model: "unknown".into(),
            tools_hash: None,
            data: json!({"type": "image", "source": {"data": "x".repeat(8192)}}),
        };
        let request = |items: Vec<ModelItem>| ModelRequest {
            model: ModelId::new("unknown"),
            session_id: None,
            system: None,
            context: ModelContext::default()
                .with_current(Input::user(""), items.into_iter().map(Arc::new).collect()),
            tools: vec![],
            max_tokens: None,
        };
        let opaque_tokens = continuation.data.to_string().len().div_ceil(4);
        let compatible = ModelItem::Continuation(continuation.clone());
        assert_eq!(
            estimate_request_tokens(request(vec![compatible.clone()]).view()),
            8 + opaque_tokens
        );
        assert_eq!(
            estimate_request_tokens(
                request(vec![
                    compatible,
                    ModelItem::Thought {
                        text: "x".repeat(8192),
                        elapsed_seconds: 1
                    }
                ])
                .view()
            ),
            8 + opaque_tokens
        );
        let incompatible = ModelItem::Continuation(crate::Continuation {
            model: "other".into(),
            ..continuation
        });
        assert_eq!(
            estimate_request_tokens(
                request(vec![
                    incompatible,
                    ModelItem::Thought {
                        text: "abcd".into(),
                        elapsed_seconds: 1
                    }
                ])
                .view()
            ),
            9
        );
    }

    #[test]
    fn neutral_requests_use_the_same_image_policy_for_multiple_inputs() {
        let data: Arc<[u8]> = encoded_image(image::ImageFormat::Png).into();
        let image = Content::Image {
            media_type: "image/png".into(),
            data,
        };
        let request = ModelRequest {
            model: ModelId::new("unknown"),
            session_id: None,
            system: None,
            context: ModelContext::default().with_current(
                Input {
                    content: vec![image.clone(), image],
                },
                vec![],
            ),
            tools: vec![],
            max_tokens: Some(50),
        };
        assert_eq!(estimate_request_tokens(request.view()), 8 + 11 * 2);
    }
}
