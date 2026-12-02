//! Select historical quotes from the canonical, branch-bounded conversation.
use ash_core::{
    AppError, AshError, Item, ItemBody, MessageContent, MessageSource, StopReason, Turn,
    TurnCursor, TurnKind, TurnResult, TurnState,
};
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum Source<'a> {
    User,
    Channel {
        channel_id: &'a str,
        sender: &'a str,
    },
    FinalAnswer,
}

#[derive(Serialize)]
struct Quote<'a> {
    #[serde(flatten)]
    source: Source<'a>,
    text: Vec<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    images_omitted: bool,
}

pub(crate) fn quotes(
    path: &[(Turn, Vec<Item>)],
    covered: TurnCursor,
    mut bytes: usize,
) -> Result<String, AshError> {
    let (target, endpoint) = match covered {
        TurnCursor::EndOfTurn { turn_id } => (turn_id, None),
        TurnCursor::ThroughItem { turn_id, item_id } => (turn_id, Some(item_id)),
    };
    let index = path
        .iter()
        .position(|(turn, _)| turn.id == target)
        .ok_or(AppError::Conflict)?;
    let mut users = Vec::new();
    let mut answers = Vec::new();
    for (i, (turn, items)) in path[..=index].iter().enumerate() {
        let full_turn = path.get(i + 1).is_some_and(|(next, _)| {
            matches!(&next.state, TurnState::Running { parent: Some(TurnCursor::EndOfTurn { turn_id }), .. }
                | TurnState::Finished { parent: Some(TurnCursor::EndOfTurn { turn_id }), .. } if *turn_id == turn.id)
        });
        let end = match (i == index, endpoint) {
            (true, Some(id)) => {
                items
                    .iter()
                    .position(|item| item.id == id)
                    .ok_or(AppError::Conflict)?
                    + 1
            }
            (true, None) if !full_turn => return Err(AppError::Conflict.into()),
            _ => items.len(),
        };
        let items = &items[..end];
        let final_start = if full_turn
            && matches!(
                &turn.state,
                TurnState::Finished {
                    execution: TurnKind::Conversation,
                    result: TurnResult::Stopped(StopReason::EndTurn),
                    ..
                }
            ) {
            let mut ends = items
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, item)| matches!(item.body, ItemBody::ResponseEnd { .. }));
            ends.next().and_then(|(last, _)| {
                let start = ends.next().map_or(0, |(previous, _)| previous + 1);
                // Reject a partial exchange or a tool round rather than guessing at a final answer.
                let output = &items[start..last];
                (end == path[i].1.len()
                    && !output
                        .iter()
                        .any(|item| matches!(item.body, ItemBody::Tool { .. })))
                .then_some((start, last))
            })
        } else {
            None
        };
        users.extend(items.iter().enumerate().filter_map(|(j, item)| {
            let ItemBody::Message {
                source, content, ..
            } = &item.body
            else {
                return None;
            };
            let source = match source {
                MessageSource::User => Source::User,
                MessageSource::Channel { channel_id, sender } => {
                    Source::Channel { channel_id, sender }
                }
                _ => return None,
            };
            quote(source, content.iter()).map(|quote| ((i, j), quote))
        }));
        if let Some((start, last)) = final_start {
            let parts = items[start..last]
                .iter()
                .filter_map(|item| match &item.body {
                    ItemBody::Message {
                        source: MessageSource::Assistant,
                        content,
                        ..
                    } => Some(content),
                    _ => None,
                })
                .flatten();
            if let Some(quote) = quote(Source::FinalAnswer, parts) {
                answers.push(((i, last), quote));
            }
        }
    }
    let cap = bytes / 4;
    let mut selected = Vec::new();
    let mut take = |entry: (_, Quote<'_>), cap: usize| -> Result<(), AshError> {
        let line =
            serde_json::to_string(&entry.1).map_err(|error| AshError::Config(error.into()))?;
        if line.len() < bytes.min(cap) {
            bytes -= line.len() + 1;
            selected.push((entry.0, line));
        }
        Ok(())
    };
    // Try the most recent correction and the initial request before filling remaining space.
    let mut users = users.into_iter();
    if let Some(initial) = users.next() {
        if let Some(latest) = users.next_back() {
            take(latest, usize::MAX)?;
            take(initial, cap)?;
        } else {
            take(initial, usize::MAX)?;
        }
    }
    for entry in users.rev() {
        take(entry, usize::MAX)?;
    }
    for entry in answers.into_iter().rev().take(2) {
        take(entry, cap)?;
    }
    selected.sort_unstable_by_key(|(position, _)| *position);
    let mut transcript = String::new();
    for (_, line) in selected {
        transcript.push_str(&line);
        transcript.push('\n');
    }
    Ok(transcript)
}

fn quote<'a>(
    source: Source<'a>,
    parts: impl Iterator<Item = &'a MessageContent>,
) -> Option<Quote<'a>> {
    let mut quote = Quote {
        source,
        text: Vec::new(),
        images_omitted: false,
    };
    for part in parts {
        match part {
            MessageContent::Text { text } => quote.text.push(text.as_str()),
            MessageContent::Image { .. } => quote.images_omitted = true,
        }
    }
    quote
        .text
        .iter()
        .any(|part| !part.trim().is_empty())
        .then_some(quote)
}
