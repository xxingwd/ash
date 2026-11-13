//! Provider usage is normalized to cumulative snapshots before reaching Runner.
use ash_core::ModelUsage;
use serde_json::Value;

pub(crate) fn openai_usage(value: &Value, completions: bool, complete: bool) -> ModelUsage {
    let (input, output, input_details, output_details) = if completions {
        (
            "prompt_tokens",
            "completion_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
        )
    } else {
        (
            "input_tokens",
            "output_tokens",
            "input_tokens_details",
            "output_tokens_details",
        )
    };
    ModelUsage {
        // OpenAI totals already contain cached input and reasoning output.
        input_tokens: value[input].as_u64(),
        output_tokens: value[output].as_u64(),
        cache_read_tokens: value[input_details]["cached_tokens"].as_u64(),
        cache_creation_tokens: None,
        reasoning_tokens: value[output_details]["reasoning_tokens"].as_u64(),
        complete,
    }
}

#[derive(Default)]
pub(crate) struct AnthropicUsage {
    ordinary_input: Option<u64>,
    snapshot: ModelUsage,
}

impl AnthropicUsage {
    pub(crate) fn update(&mut self, value: &Value) -> ModelUsage {
        self.ordinary_input = value["input_tokens"].as_u64().or(self.ordinary_input);
        self.snapshot.merge(ModelUsage {
            input_tokens: None,
            output_tokens: value["output_tokens"].as_u64(),
            cache_read_tokens: value["cache_read_input_tokens"].as_u64(),
            cache_creation_tokens: value["cache_creation_input_tokens"].as_u64(),
            reasoning_tokens: None,
            complete: false,
        });
        // Anthropic ordinary input excludes the cache read/creation counters.
        // The nested 5m/1h creation breakdown is already in the creation total.
        self.snapshot.input_tokens = self.ordinary_input.map(|ordinary| {
            ordinary
                .saturating_add(self.snapshot.cache_read_tokens.unwrap_or(0))
                .saturating_add(self.snapshot.cache_creation_tokens.unwrap_or(0))
        });
        self.snapshot
    }

    pub(crate) fn finish(&mut self) -> Option<ModelUsage> {
        let reported = self.ordinary_input.is_some()
            || self.snapshot.output_tokens.is_some()
            || self.snapshot.cache_read_tokens.is_some()
            || self.snapshot.cache_creation_tokens.is_some();
        self.snapshot.complete = true;
        reported.then_some(self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn openai_cache_and_reasoning_are_subsets_not_additional_tokens() {
        assert_eq!(
            openai_usage(
                &json!({
                    "input_tokens": 100, "output_tokens": 40,
                    "input_tokens_details": {"cached_tokens": 70},
                    "output_tokens_details": {"reasoning_tokens": 30}
                }),
                false,
                true
            ),
            ModelUsage {
                input_tokens: Some(100),
                output_tokens: Some(40),
                cache_read_tokens: Some(70),
                reasoning_tokens: Some(30),
                complete: true,
                ..ModelUsage::default()
            }
        );
    }

    #[test]
    fn unreported_usage_is_not_zero() {
        assert_eq!(
            openai_usage(&json!({"input_tokens": 0}), false, false),
            ModelUsage {
                input_tokens: Some(0),
                ..ModelUsage::default()
            }
        );
    }

    #[test]
    fn anthropic_counts_each_cache_component_once_and_merges_cumulative_output() {
        let mut usage = AnthropicUsage::default();
        usage.update(&json!({"input_tokens": 10, "output_tokens": 1,
            "cache_read_input_tokens": 100, "cache_creation_input_tokens": 20,
            "cache_creation": {"ephemeral_5m_input_tokens": 15, "ephemeral_1h_input_tokens": 5}}));
        usage.update(&json!({"output_tokens": 8}));
        usage.update(&json!({"output_tokens": 6}));
        assert_eq!(
            usage.finish(),
            Some(ModelUsage {
                input_tokens: Some(130),
                output_tokens: Some(6),
                cache_read_tokens: Some(100),
                cache_creation_tokens: Some(20),
                complete: true,
                ..ModelUsage::default()
            })
        );
    }

    #[test]
    fn input_is_unknown_without_anthropic_ordinary_input() {
        let mut usage = AnthropicUsage::default();
        let snapshot = usage.update(&json!({"cache_read_input_tokens": 100, "output_tokens": 0}));
        assert_eq!(snapshot.input_tokens, None);
        assert!(!snapshot.is_calibratable());
    }
}
