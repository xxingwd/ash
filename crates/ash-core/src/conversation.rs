use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{Content, ToolCallId, ToolOutput};

pub const MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub content: Vec<Content>,
}

impl Input {
    pub fn validate(&self) -> Result<(), crate::AshError> {
        if self.is_empty() {
            return Err(crate::AshError::Config("input must not be empty".into()));
        }
        if self.byte_len() > MAX_INPUT_BYTES {
            return Err(crate::AppError::PayloadTooLarge.into());
        }
        self.content.iter().try_for_each(Content::validate)
    }

    #[must_use]
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            content: vec![Content::Text(text.into())],
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
            || self.content.iter().all(|content| match content {
                Content::Text(text) => text.trim().is_empty(),
                Content::Image { data, .. } => data.is_empty(),
            })
    }

    /// Approximate owned payload bytes without serializing image bytes as JSON integers.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.content
            .iter()
            .map(Content::byte_len)
            .fold(0usize, usize::saturating_add)
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .map(Content::display_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Same text as [`Self::text`], moving the only text segment instead of cloning it.
    #[must_use]
    pub fn into_text(self) -> String {
        let mut contents = self.content.into_iter();
        let Some(first) = contents.next() else {
            return String::new();
        };
        let Some(second) = contents.next() else {
            return match first {
                Content::Text(text) => text,
                Content::Image { media_type, .. } => format!("[image: {media_type}]"),
            };
        };
        let mut text = first.display_text();
        text.push('\n');
        text.push_str(&second.display_text());
        for content in contents {
            text.push('\n');
            text.push_str(&content.display_text());
        }
        text
    }

    /// First non-blank text, without surrounding whitespace. Internal newlines stay.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.content.iter().find_map(|content| match content {
            Content::Text(text) => {
                let trimmed = text.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            Content::Image { .. } => None,
        })
    }
}

impl From<String> for Input {
    fn from(value: String) -> Self {
        Self::user(value)
    }
}

impl From<&str> for Input {
    fn from(value: &str) -> Self {
        Self::user(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: String,
    pub arguments: serde_json::Value,
    pub result: Result<ToolOutput, String>,
}

/// Opaque continuation data. Only its originating protocol and model interpret it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continuation {
    pub tools_hash: Option<String>,
    pub protocol: String,
    pub model: String,
    pub data: serde_json::Value,
}

/// A provider-neutral atom in an execution-local model projection.
///
/// This has no durable identity, queue ownership or execution lifecycle. It is
/// not the persistent content Item in the Turn model. Providers may translate
/// several ModelItems into one API message, or one ModelItem into several.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ModelItem {
    Input(Arc<Input>),
    Text(String),
    Context(crate::ContextRecord),
    /// A model response boundary, including responses with no visible output.
    ResponseEnd,
    /// Invalidates every provider continuation before this point during replay.
    ContinuationReset,
    Thought {
        text: String,
        elapsed_seconds: u64,
    },
    ToolCall(ToolCall),
    Continuation(Continuation),
}

impl ModelItem {
    pub fn tool_call(&self) -> Option<&ToolCall> {
        match self {
            Self::ToolCall(call) => Some(call),
            _ => None,
        }
    }
}

/// Durable execution statistics. The completed tool-call count is derived from
/// confirmed tool Parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Locally measured time from first output to response end, summed across
    /// model attempts (including retries and compaction). Zero means no measured
    /// output or an interval shorter than one millisecond.
    pub generation_ms: u64,
}

impl Usage {
    pub fn covers(self, previous: Self) -> bool {
        self.input_tokens >= previous.input_tokens
            && self.output_tokens >= previous.output_tokens
            && self.generation_ms >= previous.generation_ms
    }

    #[must_use]
    pub const fn saturating_add(self, other: Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_add(other.input_tokens),
            output_tokens: self.output_tokens.saturating_add(other.output_tokens),
            generation_ms: self.generation_ms.saturating_add(other.generation_ms),
        }
    }
}

/// Execution-local model projection. It has no persistence, totals or lifecycle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelContext {
    budget_checkpoint: Option<crate::BudgetCheckpoint>,
    summary: Option<String>,
    baseline: Option<(Vec<crate::ContextRecord>, String)>,
    history: Vec<(Arc<Input>, Vec<Arc<ModelItem>>)>,
    current: Option<(Arc<Input>, Vec<Arc<ModelItem>>)>,
}
impl ModelContext {
    pub fn budget_checkpoint(&self) -> Option<&crate::BudgetCheckpoint> {
        self.budget_checkpoint.as_ref()
    }

    pub fn set_budget_checkpoint(&mut self, checkpoint: Option<crate::BudgetCheckpoint>) {
        self.budget_checkpoint = checkpoint;
    }

    /// A changed context prefix invalidates opaque provider continuations.
    pub fn with_summary(mut self, summary: String) -> Self {
        self.summary = Some(summary);
        self.invalidate_continuations();
        self
    }
    /// Replace a confirmed history prefix while preserving the latest current
    /// exchange, including tool results appended after the plan was created.
    pub fn compact(
        &mut self,
        history_count: usize,
        summary: String,
    ) -> Result<(), crate::AshError> {
        if history_count > self.history.len() {
            return Err(crate::AppError::Conflict.into());
        }
        let baseline = self.effective_context().into_updates();
        self.history.drain(..history_count);
        let system = crate::render_system(&baseline);
        self.reset_baseline(baseline, system);
        self.summary = Some(summary);
        Ok(())
    }
    /// Replace the confirmed prefix of a long execution, retaining its later tail.
    pub fn compact_execution(
        &mut self,
        item_count: usize,
        summary: String,
    ) -> Result<(), crate::AshError> {
        let baseline = self.effective_context().into_updates();
        let (input, items) = self.current.as_mut().ok_or(crate::AppError::Conflict)?;
        if item_count > items.len() {
            return Err(crate::AppError::Conflict.into());
        }
        items.drain(..item_count);
        *input = Arc::new(Self::continuation_input());
        self.history.clear();
        let system = crate::render_system(&baseline);
        self.reset_baseline(baseline, system);
        self.summary = Some(summary);
        Ok(())
    }
    pub fn continuation_input() -> Input {
        "Continue the execution using the summary and the following inputs.".into()
    }
    pub fn finish_current(mut self) -> Self {
        if let Some(exchange) = self.current.take() {
            self.history.push(exchange);
        }
        self
    }
    pub fn retain_continuations(&mut self, tools_hash: &str) {
        for (_, items) in self.history.iter_mut().chain(self.current.iter_mut()) {
            items.retain(|item|!matches!(item.as_ref(),ModelItem::Continuation(data) if data.tools_hash.as_deref()!=Some(tools_hash)));
        }
    }
    pub fn invalidate_continuations(&mut self) {
        self.budget_checkpoint = None;
        for (_, items) in self.history.iter_mut().chain(self.current.iter_mut()) {
            items.retain(|item| !matches!(item.as_ref(), ModelItem::Continuation(_)));
        }
    }
    pub fn with_current(
        mut self,
        input: impl Into<Arc<Input>>,
        items: Vec<Arc<ModelItem>>,
    ) -> Self {
        self.current = Some((input.into(), items));
        self
    }
    pub fn push(&mut self, input: Input, items: Vec<Arc<ModelItem>>) {
        self.history.push((Arc::new(input), items));
    }
    pub fn append_current(
        &mut self,
        items: impl IntoIterator<Item = Arc<ModelItem>>,
    ) -> Result<(), crate::AshError> {
        let (_, output) = self.current.as_mut().ok_or(crate::AppError::Conflict)?;
        for item in items {
            if matches!(item.as_ref(), ModelItem::ContinuationReset) {
                self.budget_checkpoint = None;
                for previous in self
                    .history
                    .iter_mut()
                    .map(|(_, items)| items)
                    .chain(std::iter::once(&mut *output))
                {
                    previous.retain(|item| !matches!(item.as_ref(), ModelItem::Continuation(_)));
                }
            }
            output.push(item);
        }
        Ok(())
    }
    pub fn without_current(mut self) -> Self {
        self.current = None;
        self
    }
    /// Initial values followed by chronological updates in this window.
    fn iter_context_updates(&self) -> impl Iterator<Item = &crate::ContextRecord> {
        self.baseline.iter().flat_map(|(values, _)| values).chain(
            self.history
                .iter()
                .chain(self.current.iter())
                .flat_map(|(_, items)| items.iter())
                .filter_map(|item| match item.as_ref() {
                    ModelItem::Context(update) => Some(update),
                    _ => None,
                }),
        )
    }
    pub fn context_updates(&self) -> Vec<crate::ContextRecord> {
        self.iter_context_updates().cloned().collect()
    }
    pub fn effective_context(&self) -> crate::EffectiveContext {
        self.iter_context_updates().collect()
    }
    pub fn baseline(&self) -> Option<&[crate::ContextRecord]> {
        self.baseline.as_ref().map(|(values, _)| values.as_slice())
    }
    pub fn system(&self) -> Option<&str> {
        self.baseline.as_ref().map(|(_, system)| system.as_str())
    }
    pub fn with_baseline(mut self, values: Vec<crate::ContextRecord>, system: String) -> Self {
        self.reset_baseline(values, system);
        self
    }
    /// Start a new window without replaying updates or continuations from the previous one.
    pub fn reset_baseline(&mut self, values: Vec<crate::ContextRecord>, system: String) {
        self.budget_checkpoint = None;
        self.baseline = Some((values, system));
        for (_, items) in self.history.iter_mut().chain(self.current.iter_mut()) {
            items.retain(|item| {
                !matches!(
                    item.as_ref(),
                    ModelItem::Context(_)
                        | ModelItem::Continuation(_)
                        | ModelItem::ContinuationReset
                )
            });
        }
    }
    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }
    pub fn history(&self) -> &[(Arc<Input>, Vec<Arc<ModelItem>>)] {
        &self.history
    }
    /// Replace items in completed exchanges of a derived model projection.
    pub fn replace_history_items(
        &mut self,
        mut replace: impl FnMut(&ModelItem) -> Option<ModelItem>,
    ) -> usize {
        let mut replaced = 0;
        for (_, items) in &mut self.history {
            for item in items {
                if let Some(next) = replace(item) {
                    *item = Arc::new(next);
                    replaced += 1;
                }
            }
        }
        replaced
    }
    /// Replace items in the current exchange of a derived model projection.
    pub fn replace_current_items(
        &mut self,
        mut replace: impl FnMut(&ModelItem) -> Option<ModelItem>,
    ) {
        if let Some((_, items)) = &mut self.current {
            for item in items {
                if let Some(next) = replace(item) {
                    *item = Arc::new(next);
                }
            }
        }
    }
    /// Discard private continuations that depend on an edited prompt suffix.
    pub fn discard_continuations_from(&mut self, from: usize) {
        let mut index = 0;
        for (_, items) in self.history.iter_mut().chain(self.current.iter_mut()) {
            items.retain(|item| {
                let keep = index < from || !matches!(item.as_ref(), ModelItem::Continuation(_));
                index += 1;
                keep
            });
        }
    }
    pub fn current(&self) -> Option<(&Input, &[Arc<ModelItem>])> {
        self.current
            .as_ref()
            .map(|(input, items)| (input.as_ref(), items.as_slice()))
    }
    pub fn compact_prompt(&self) -> Result<Option<String>, serde_json::Error> {
        if self.history.is_empty() {
            return Ok(None);
        }
        let history = self
            .history
            .iter()
            .map(|(input, items)| {
                let outputs = summary_items(items);
                serde_json::json!({"input": Input {content: summary_content(&input.content)}, "outputs": outputs})
            })
            .collect::<Vec<_>>();
        serde_json::to_string(
            &serde_json::json!({"previous_summary": self.summary, "history": history}),
        )
        .map(Some)
    }
}

fn summary_content(content: &[Content]) -> Vec<Content> {
    content
        .iter()
        .map(|part| match part {
            Content::Text(_) => part.clone(),
            Content::Image { media_type, .. } => {
                Content::Text(format!("[Image omitted from summary: {media_type}]"))
            }
        })
        .collect()
}

fn summary_items(items: &[Arc<ModelItem>]) -> Vec<ModelItem> {
    items
        .iter()
        .filter_map(|item| match item.as_ref() {
            ModelItem::Continuation(_)
            | ModelItem::Context(_)
            | ModelItem::ResponseEnd
            | ModelItem::ContinuationReset => None,
            ModelItem::Input(input) => Some(ModelItem::Input(Arc::new(Input {
                content: summary_content(&input.content),
            }))),
            ModelItem::ToolCall(call) => {
                let mut call = call.clone();
                if let Ok(output) = &mut call.result {
                    output.attachments = summary_content(&output.attachments);
                }
                Some(ModelItem::ToolCall(call))
            }
            item => Some(item.clone()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_projection_keeps_existing_serialized_variant_tags() {
        let items = [
            ModelItem::Input(Arc::new(Input::user("supplement"))),
            ModelItem::Text("answer".into()),
            ModelItem::Thought {
                text: "reasoning".into(),
                elapsed_seconds: 2,
            },
            ModelItem::ResponseEnd,
            ModelItem::ContinuationReset,
        ];
        let json = serde_json::to_value(&items).unwrap();
        insta::assert_json_snapshot!(json, @r#"
        [
          {
            "Input": {
              "content": [
                {
                  "Text": "supplement"
                }
              ]
            }
          },
          {
            "Text": "answer"
          },
          {
            "Thought": {
              "elapsed_seconds": 2,
              "text": "reasoning"
            }
          },
          "ResponseEnd",
          "ContinuationReset"
        ]
        "#);
        assert_eq!(
            serde_json::from_value::<Vec<ModelItem>>(json).unwrap(),
            items
        );
    }

    #[test]
    fn updates_preserve_the_window_baseline_and_existing_items() {
        let value = |body: &str| {
            crate::ContextRecord::new(crate::ContextUpdate::Instructions {
                files: vec![crate::InstructionFile {
                    path: "AGENTS.md".into(),
                    body: body.into(),
                }],
            })
        };
        let initial = value("initial");
        let changed = value("changed");
        let mut context = ModelContext::default()
            .with_baseline(vec![initial.clone()], "frozen initial system".into())
            .with_current(
                Input::user("input"),
                vec![Arc::new(ModelItem::Text("answer".into()))],
            );
        let before = context.current().unwrap().1[0].clone();
        context
            .append_current([Arc::new(ModelItem::Context(changed.clone()))])
            .unwrap();
        assert_eq!(context.baseline(), Some(std::slice::from_ref(&initial)));
        assert_eq!(context.system(), Some("frozen initial system"));
        assert!(Arc::ptr_eq(&before, &context.current().unwrap().1[0]));
        assert_eq!(context.effective_context().into_updates(), vec![changed]);
    }

    #[test]
    fn compaction_promotes_latest_values_from_retained_history_and_current_output() {
        let value = |body: &str| {
            crate::ContextRecord::new(crate::ContextUpdate::Instructions {
                files: vec![crate::InstructionFile {
                    path: "AGENTS.md".into(),
                    body: body.into(),
                }],
            })
        };
        let initial = value("initial");
        let mut context = ModelContext::default()
            .with_baseline(vec![initial.clone()], crate::render_system(&[initial]));
        context.push(
            "covered".into(),
            vec![Arc::new(ModelItem::Context(value("covered")))],
        );
        context.push(
            "retained".into(),
            vec![
                Arc::new(ModelItem::Context(value("retained"))),
                Arc::new(ModelItem::Text("keep".into())),
            ],
        );
        context = context.with_current(
            Input::user("current"),
            vec![
                Arc::new(ModelItem::Context(value("latest"))),
                Arc::new(ModelItem::Text("current answer".into())),
            ],
        );
        context.compact(1, "summary".into()).unwrap();
        assert_eq!(context.baseline(), Some([value("latest")].as_slice()));
        assert_eq!(
            context.system(),
            Some(crate::render_system(&[value("latest")]).as_str())
        );
        assert_eq!(context.summary(), Some("summary"));
        assert_eq!(context.history().len(), 1);
        assert_eq!(
            context.history()[0].1.as_slice(),
            [Arc::new(ModelItem::Text("keep".into()))]
        );
        assert_eq!(
            context.current().unwrap().1,
            [Arc::new(ModelItem::Text("current answer".into()))]
        );
    }

    #[test]
    fn continuation_resets_clear_all_prior_exchanges_but_keep_later_items() {
        let historical = Arc::new(continuation());
        let previous_text = Arc::new(ModelItem::Text("previous answer".into()));
        let current_text = Arc::new(ModelItem::Text("current answer".into()));
        let reset = Arc::new(ModelItem::ContinuationReset);
        let fresh = Arc::new(continuation());
        let mut context = ModelContext::default().with_current(
            Input::user("current"),
            vec![current_text.clone(), historical.clone()],
        );
        context.push(
            "previous".into(),
            vec![previous_text.clone(), historical.clone()],
        );
        context
            .append_current([
                Arc::new(continuation()),
                reset.clone(),
                Arc::new(ModelItem::ResponseEnd),
                fresh.clone(),
            ])
            .unwrap();
        assert_eq!(context.history()[0].1, vec![previous_text]);
        assert_eq!(
            context.current().unwrap().1,
            [current_text, reset, Arc::new(ModelItem::ResponseEnd), fresh]
        );
        assert!(matches!(historical.as_ref(), ModelItem::Continuation(_)));
    }

    #[test]
    fn appending_a_reset_without_a_current_exchange_does_not_change_history() {
        let mut context = ModelContext::default();
        context.push("previous".into(), vec![Arc::new(continuation())]);
        let before = context.clone();
        assert!(context
            .append_current([Arc::new(ModelItem::ContinuationReset)])
            .is_err());
        assert_eq!(context, before);
    }

    #[test]
    fn execution_compaction_rebuilds_the_system_from_frozen_effective_records() {
        let original: crate::ContextRecord = crate::ContextUpdate::Section {
            source: "module".into(),
            key: "guidance".into(),
            text: Some("original guidance".into()),
        }
        .into();
        let mut latest: crate::ContextRecord = crate::ContextUpdate::Instructions {
            files: vec![crate::InstructionFile {
                path: "AGENTS.md".into(),
                body: "new renderer must not appear".into(),
            }],
        }
        .into();
        latest.text = "legacy frozen instruction body".into();
        latest.model_text = "legacy frozen update body".into();
        let revoked: crate::ContextRecord = original.update.revoked().unwrap().into();
        let answer = Arc::new(ModelItem::Text("retained answer".into()));
        let mut context = ModelContext::default()
            .with_baseline(vec![original], "previous frozen system".into())
            .with_current(
                Input::user("current"),
                vec![
                    Arc::new(ModelItem::Text("covered answer".into())),
                    Arc::new(ModelItem::Context(latest.clone())),
                    Arc::new(ModelItem::Context(revoked.clone())),
                    Arc::new(continuation()),
                    Arc::new(ModelItem::ContinuationReset),
                    answer.clone(),
                    Arc::new(ModelItem::ResponseEnd),
                ],
            );
        context.push("covered history".into(), vec![Arc::new(continuation())]);
        context
            .compact_execution(1, "execution summary".into())
            .unwrap();
        let system = context.system().unwrap();
        assert!(system.contains(&latest.text));
        assert!(!system.contains("new renderer must not appear"));
        assert!(!system.contains("original guidance"));
        assert!(!system.contains("legacy frozen update body"));
        assert_eq!(context.baseline().unwrap().len(), 2);
        assert!(context.baseline().unwrap().contains(&latest));
        assert!(context.baseline().unwrap().contains(&revoked));
        assert!(context.history().is_empty());
        assert_eq!(
            context.current().unwrap().0,
            &ModelContext::continuation_input()
        );
        assert_eq!(
            context.current().unwrap().1,
            [answer, Arc::new(ModelItem::ResponseEnd)]
        );
        assert_eq!(context.summary(), Some("execution summary"));
    }

    #[test]
    fn invalid_compaction_bounds_do_not_mutate_the_model_window() {
        let mut context = ModelContext::default().with_current(Input::user("current"), vec![]);
        let before = context.clone();
        assert!(context.compact(1, "invalid".into()).is_err());
        assert_eq!(context, before);
        assert!(context.compact_execution(1, "invalid".into()).is_err());
        assert_eq!(context, before);
    }

    #[test]
    fn summary_input_excludes_context_records_and_replay_control_markers() {
        let record: crate::ContextRecord = crate::ContextUpdate::Section {
            source: "module".into(),
            key: "guidance".into(),
            text: Some("external guidance".into()),
        }
        .into();
        let mut context = ModelContext::default();
        context.push(
            "previous".into(),
            vec![
                Arc::new(ModelItem::Context(record)),
                Arc::new(ModelItem::ContinuationReset),
                Arc::new(ModelItem::ResponseEnd),
                Arc::new(ModelItem::Text("answer".into())),
            ],
        );
        let prompt = context.compact_prompt().unwrap().unwrap();
        let data: serde_json::Value = serde_json::from_str(&prompt).unwrap();
        assert_eq!(
            data["history"][0]["outputs"],
            serde_json::json!([{"Text": "answer"}])
        );
    }

    #[test]
    fn inputs_reject_unsupported_image_formats_even_with_valid_text() {
        let input = Input {
            content: vec![
                Content::Text("inspect this image".into()),
                Content::Image {
                    media_type: "image/svg+xml".into(),
                    data: vec![1].into(),
                },
            ],
        };
        assert!(matches!(
            input.validate(),
            Err(crate::AshError::Config(message)) if message.to_string().contains("unsupported image media type")
        ));
    }

    #[test]
    fn inputs_reject_empty_images_even_with_valid_text() {
        let input = Input {
            content: vec![
                Content::Text("inspect this image".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: Vec::new().into(),
                },
            ],
        };
        assert!(matches!(
            input.validate(),
            Err(crate::AshError::Config(message)) if message.to_string().contains("image must not be empty")
        ));
    }

    #[test]
    fn continuations_stored_without_a_tools_hash_still_deserialize() {
        let stored = serde_json::json!({"protocol":"anthropic","model":"api-model","data":{}});
        let continuation: Continuation = serde_json::from_value(stored).unwrap();
        assert_eq!(continuation.tools_hash, None);
    }

    #[test]
    fn title_drops_surrounding_whitespace_but_keeps_internal_newlines() {
        let input = Input {
            content: vec![
                Content::Image {
                    media_type: "image/png".into(),
                    data: std::sync::Arc::<[u8]>::from(vec![1]),
                },
                Content::Text("  \nHello\nworld  ".into()),
            ],
        };
        assert_eq!(input.title(), Some("Hello\nworld"));
        assert_eq!(Input::user("   ").title(), None);
    }

    #[test]
    fn into_text_moves_a_single_segment_and_joins_the_rest() {
        let single = Input::user("answer");
        assert_eq!(single.clone().into_text(), single.text());
        let mixed = Input {
            content: vec![
                Content::Text("a".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: std::sync::Arc::<[u8]>::from(vec![1]),
                },
            ],
        };
        assert_eq!(mixed.clone().into_text(), mixed.text());
    }

    fn continuation() -> ModelItem {
        ModelItem::Continuation(Continuation {
            tools_hash: None,
            protocol: "test".into(),
            model: "model".into(),
            data: serde_json::json!({"signature":"private-token"}),
        })
    }

    #[test]
    fn a_changed_summary_preserves_exchanges_but_invalidates_provider_continuations() {
        let items = vec![
            Arc::new(ModelItem::Text("retained answer".into())),
            Arc::new(continuation()),
        ];
        let mut context =
            ModelContext::default().with_current(Input::user("current input"), items.clone());
        context.push("previous input".into(), items.clone());
        let context = context.with_summary("new summary".into());
        assert_eq!(context.history()[0].0.text(), "previous input");
        assert_eq!(context.current().unwrap().0.text(), "current input");
        assert_eq!(context.history()[0].1, vec![items[0].clone()]);
        assert_eq!(context.current().unwrap().1, context.history()[0].1);
        assert_eq!(items.len(), 2, "the original shared items remain immutable");
    }

    #[test]
    fn summary_input_keeps_tool_exchanges_without_image_payloads_or_private_continuations() {
        let image = Content::Image {
            media_type: "image/png".into(),
            data: b"huge-base64-image".as_slice().into(),
        };
        let mut context = ModelContext::default();
        context.push(
            Input {
                content: vec![image.clone()],
            },
            vec![
                Arc::new(continuation()),
                Arc::new(ModelItem::ToolCall(ToolCall {
                    id: ToolCallId::from_provider("call"),
                    name: "read".into(),
                    arguments: serde_json::json!({"path":"picture.png"}),
                    result: Ok(ToolOutput {
                        text: "tool result".into(),
                        attachments: vec![image],
                        ..Default::default()
                    }),
                })),
            ],
        );
        let prompt = context.compact_prompt().unwrap().unwrap();
        assert!(prompt.contains("picture.png") && prompt.contains("tool result"));
        assert!(prompt.contains("Image omitted from summary: image/png"));
        assert!(!prompt.contains("huge-base64-image") && !prompt.contains("private-token"));
        assert_eq!(context.history()[0].1.len(), 2);
    }
}
