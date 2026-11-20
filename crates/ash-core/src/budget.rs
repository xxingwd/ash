//! Durable calibration for an unchanged request prefix, not an execution usage total.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ModelRequestRef, RequestEstimate};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestScope {
    pub identity: String,
    pub prefix_len: usize,
    pub prefix_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetCheckpoint {
    pub version: u32,
    pub scope: RequestScope,
    pub estimated_input: usize,
    pub observed_input: u64,
}

impl RequestEstimate {
    /// Output is reserved once from a shared context window. A small margin covers estimator error.
    pub fn input_budget(self, context_window: usize) -> usize {
        let margin = if context_window >= 1024 {
            (context_window / 100).min(1024)
        } else {
            0
        };
        context_window
            .saturating_sub(self.output_reserve.unwrap_or(0) as usize)
            .saturating_sub(margin)
    }
}

impl RequestScope {
    pub fn capture(request: ModelRequestRef<'_>, route: &str, budget_key: Option<&str>) -> Self {
        let identity = hash(&(
            route,
            request.model,
            request.system,
            request.context.summary(),
            request.tools,
            budget_key,
        ));
        let (prefix_len, prefix_hash) = prefix(request, usize::MAX);
        Self {
            identity,
            prefix_len,
            prefix_hash,
        }
    }

    fn matches(&self, request: ModelRequestRef<'_>, route: &str, budget_key: Option<&str>) -> bool {
        let current = Self::capture(request, route, budget_key);
        current.identity == self.identity
            && current.prefix_len >= self.prefix_len
            && prefix(request, self.prefix_len).1 == self.prefix_hash
    }
}

impl BudgetCheckpoint {
    /// Returns None after edits, window/configuration changes, or an estimator version change.
    pub fn calibrated_tokens(
        &self,
        request: ModelRequestRef<'_>,
        route: &str,
        budget_key: Option<&str>,
        estimate: RequestEstimate,
    ) -> Option<usize> {
        if self.version != estimate.version
            || estimate.input_tokens < self.estimated_input
            || !self.scope.matches(request, route, budget_key)
        {
            return None;
        }
        let observed = usize::try_from(self.observed_input).ok()?;
        Some(observed.saturating_add(estimate.input_tokens - self.estimated_input))
    }
}

fn prefix(request: ModelRequestRef<'_>, limit: usize) -> (usize, String) {
    let mut digest = Sha256::new();
    let mut count = 0;
    for (input, items) in request
        .context
        .history()
        .iter()
        .map(|(input, items)| (input.as_ref(), items.as_slice()))
        .chain(request.context.current())
    {
        if count == limit {
            break;
        }
        digest.update(hash(&("input", input)).as_bytes());
        count += 1;
        for item in items {
            if count == limit {
                break;
            }
            digest.update(hash(&("item", item)).as_bytes());
            count += 1;
        }
    }
    (count, format!("{:x}", digest.finalize()))
}

fn hash(value: &impl Serialize) -> String {
    // These inputs contain only serializable model data, never arbitrary map keys or floats.
    let mut digest = Sha256::new();
    struct Writer<'a>(&'a mut Sha256);
    impl std::io::Write for Writer<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let _ = serde_json::to_writer(Writer(&mut digest), value);
    format!("{:x}", digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Input, ModelContext, ModelId, ModelItem, ModelRequest, REQUEST_ESTIMATE_VERSION};
    use std::sync::Arc;

    fn request() -> ModelRequest {
        ModelRequest {
            model: ModelId::new("test"),
            session_id: None,
            system: Some("system".into()),
            context: ModelContext::default().with_current(Input::user("question"), vec![]),
            tools: vec![],
            max_tokens: None,
        }
    }
    fn estimate(tokens: usize) -> RequestEstimate {
        RequestEstimate {
            input_tokens: tokens,
            output_reserve: None,
            payload_bytes: None,
            version: REQUEST_ESTIMATE_VERSION,
        }
    }
    fn checkpoint(request: &ModelRequest) -> BudgetCheckpoint {
        BudgetCheckpoint {
            version: REQUEST_ESTIMATE_VERSION,
            scope: RequestScope::capture(request.view(), "route", Some("config")),
            estimated_input: 100,
            observed_input: 150,
        }
    }
    #[test]
    fn calibration_adds_only_new_content_after_the_measured_prefix() {
        let mut request = request();
        let checkpoint = checkpoint(&request);
        request
            .context
            .append_current([
                Arc::new(ModelItem::Text("answer".into())),
                Arc::new(ModelItem::ResponseEnd),
            ])
            .unwrap();
        assert_eq!(
            checkpoint.calibrated_tokens(request.view(), "route", Some("config"), estimate(130)),
            Some(180)
        );
    }
    #[test]
    fn changes_to_the_prefix_or_configuration_invalidate_calibration() {
        let original = request();
        let checkpoint = checkpoint(&original);
        let mut edited = original.clone();
        edited.context = ModelContext::default().with_current(Input::user("edited"), vec![]);
        assert_eq!(
            checkpoint.calibrated_tokens(edited.view(), "route", Some("config"), estimate(100)),
            None
        );
        assert_eq!(
            checkpoint.calibrated_tokens(original.view(), "other", Some("config"), estimate(100)),
            None
        );
        assert_eq!(
            checkpoint.calibrated_tokens(
                original.view(),
                "route",
                Some("new config"),
                estimate(100)
            ),
            None
        );
        let mut changed = original.clone();
        changed.system = Some("changed".into());
        assert_eq!(
            checkpoint.calibrated_tokens(changed.view(), "route", Some("config"), estimate(100)),
            None
        );
        changed = original.clone();
        changed.model = ModelId::new("different");
        assert_eq!(
            checkpoint.calibrated_tokens(changed.view(), "route", Some("config"), estimate(100)),
            None
        );
    }
    #[test]
    fn unknown_versions_and_smaller_estimates_fall_back_to_full_estimation() {
        let request = request();
        let checkpoint = checkpoint(&request);
        let mut outdated = estimate(100);
        outdated.version += 1;
        assert_eq!(
            checkpoint.calibrated_tokens(request.view(), "route", Some("config"), outdated),
            None
        );
        assert_eq!(
            checkpoint.calibrated_tokens(request.view(), "route", Some("config"), estimate(99)),
            None
        );
    }
    #[test]
    fn image_sizing_v1_checkpoints_fall_back_to_the_current_estimate() {
        let request = request();
        let mut checkpoint = checkpoint(&request);
        checkpoint.version = 1;
        assert_eq!(
            checkpoint.calibrated_tokens(request.view(), "route", Some("config"), estimate(100)),
            None
        );
    }

    #[test]
    fn checkpoints_before_structured_output_estimation_fall_back_to_the_current_estimate() {
        let request = request();
        let mut checkpoint = checkpoint(&request);
        checkpoint.version = 2;
        assert_eq!(
            checkpoint.calibrated_tokens(request.view(), "route", Some("config"), estimate(120)),
            None
        );
    }

    #[test]
    fn moving_a_current_exchange_into_history_preserves_the_prefix() {
        let mut request = request();
        let checkpoint = checkpoint(&request);
        request.context = request
            .context
            .finish_current()
            .with_current(Input::user("next"), vec![]);
        assert_eq!(
            checkpoint.calibrated_tokens(request.view(), "route", Some("config"), estimate(120)),
            Some(170)
        );
    }
}
