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
    if std::mem::discriminant(&previous.body) != std::mem::discriminant(&next.body)
        || (ended && previous.body != next.body)
    {
        return Err(AppError::Conflict);
    }
    if let PartBody::Tool {
        call_id,
        name,
        progress,
        ..
    } = &previous.body
    {
        let PartBody::Tool {
            call_id: next_id,
            name: next_name,
            progress: next_progress,
            ..
        } = &next.body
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
