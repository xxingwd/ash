//! Payload byte admission, deliberately separate from model token estimates.

use ash_core::{Content, Input, ModelContext, ModelItem};
use std::sync::Arc;

pub(crate) fn context_bytes(context: &ModelContext) -> usize {
    context
        .history()
        .iter()
        .map(|(input, items)| input_bytes(input).saturating_add(items_bytes(items)))
        .chain(
            context
                .current()
                .map(|(input, items)| input_bytes(input).saturating_add(items_bytes(items))),
        )
        .fold(0, usize::saturating_add)
        .saturating_add(context.summary().map_or(0, str::len))
}

fn input_bytes(input: &Input) -> usize {
    input
        .content
        .iter()
        .map(content_bytes)
        .fold(0, usize::saturating_add)
}

fn content_bytes(content: &Content) -> usize {
    match content {
        Content::Text(text) => text.len(),
        Content::Image { media_type, data } => media_type
            .len()
            .saturating_add(data.len().div_ceil(3).saturating_mul(4)),
    }
}

fn items_bytes(items: &[Arc<ModelItem>]) -> usize {
    items
        .iter()
        .map(|item| match item.as_ref() {
            ModelItem::ResponseEnd | ModelItem::ContinuationReset => 0,
            ModelItem::Context(update) => update.model_input().byte_len(),
            ModelItem::Input(input) => input.byte_len(),
            ModelItem::Continuation(data) => data.data.to_string().len(),
            ModelItem::Text(text) | ModelItem::Thought { text, .. } => text.len(),
            ModelItem::ToolCall(call) => {
                let result = match &call.result {
                    Ok(output) => input_bytes(&output.model_input()),
                    Err(error) => error.len(),
                };
                call.name
                    .len()
                    .saturating_add(call.arguments.to_string().len())
                    .saturating_add(result)
            }
        })
        .fold(0, usize::saturating_add)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn byte_admission_still_counts_image_payload_independently_of_vision_tokens() {
        let context = ModelContext::default().with_current(
            Input {
                content: vec![Content::Image {
                    media_type: "image/png".into(),
                    data: vec![0; 3000].into(),
                }],
            },
            Vec::new(),
        );
        assert_eq!(context_bytes(&context), "image/png".len() + 4000);
    }
}
