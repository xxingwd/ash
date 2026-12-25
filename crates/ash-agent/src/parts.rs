//! Pure part validation shared by in-memory and persistent execution hosts.
//! Hosts retain ownership of completion tracking, budgets, staging and installation.

use ash_core::{AppError, Part, PartBody, ToolProgress};
use std::collections::HashSet;

/// Validate a replacement selected by matching PartId, without changing either part.
/// The host supplies whether the previous part has finished. Finished bodies are
/// immutable; tool identity and running arguments cannot change during execution.
///
/// # Errors
/// Returns `AppError::Conflict` for incompatible kinds, completed bodies or tool transitions.
pub fn validate_part_update(previous: &Part, next: &Part, ended: bool) -> Result<(), AppError> {
    let same_kind = match (previous.body.output(), next.body.output()) {
        (Some(ash_core::ItemBody::Message { .. }), Some(ash_core::ItemBody::Message { .. })) => {
            previous.body.text().is_some() == next.body.text().is_some()
        }
        (Some(a), Some(b)) => std::mem::discriminant(a) == std::mem::discriminant(b),
        (None, None) => true,
        _ => false,
    };
    if previous.parent_tool_id != next.parent_tool_id
        || !same_kind
        || !next.is_valid()
        || (ended && previous.body != next.body)
    {
        return Err(AppError::Conflict);
    }
    if let PartBody::Output(ash_core::ItemBody::Tool {
        call_id,
        name,
        progress,
        ..
    }) = &previous.body
    {
        let PartBody::Output(ash_core::ItemBody::Tool {
            call_id: next_id,
            name: next_name,
            progress: next_progress,
            ..
        }) = &next.body
        else {
            return Err(AppError::Conflict);
        };
        if call_id != next_id
            || name != next_name
            || (matches!(progress, ToolProgress::Running { .. })
                && !matches!(next_progress, ToolProgress::Finished { .. })
                && progress != next_progress)
        {
            return Err(AppError::Conflict);
        }
    }
    Ok(())
}

/// Validate unique, confirmable staged parts and their order relative to the
/// temporary tail. Retained parts keep their order, followed by any new parts.
/// This does not validate individual replacements, budgets or host-owned facts.
///
/// # Errors
/// Returns `AppError::Conflict` for duplicate IDs, unfinished parts or reordered parts.
pub fn validate_stage_order(current: &[Part], staged: &[Part]) -> Result<(), AppError> {
    let ids: HashSet<_> = staged.iter().map(|part| part.id).collect();
    if ids.len() != staged.len() || staged.iter().any(|part| !part.is_confirmable()) {
        return Err(AppError::Conflict);
    }
    let order = current
        .iter()
        .filter(|part| ids.contains(&part.id))
        .map(|part| part.id)
        .chain(
            staged
                .iter()
                .filter(|part| !current.iter().any(|old| old.id == part.id))
                .map(|part| part.id),
        );
    if order.ne(staged.iter().map(|part| part.id)) {
        return Err(AppError::Conflict);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ItemBody, MessageContent};

    #[test]
    fn a_text_id_cannot_be_replaced_by_image_or_reasoning_before_ending() {
        let text = Part::text("working");
        for body in [
            Part::assistant_message(MessageContent::Image {
                media_type: "image/png".into(),
                data: vec![0].into(),
                alt: None,
            }),
            ItemBody::Reasoning {
                text: "working".into(),
                elapsed_seconds: 0,
            },
        ] {
            let replacement = Part {
                parent_tool_id: None,
                id: text.id,
                body: PartBody::Output(body),
                provider: None,
            };
            assert!(matches!(
                validate_part_update(&text, &replacement, false),
                Err(AppError::Conflict)
            ));
        }
    }
}
