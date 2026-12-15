//! Print confirmed assistant messages from Item history and live events.
use anyhow::{bail, Context, Result};
use ash_app::{
    session::{
        HistoryCut, HistoryDirection, HistoryItem, HistoryRead, ItemDetail, HISTORY_PAGE_LIMIT,
    },
    session_publication::{
        BranchScope, Delivery, Event, ExecutionResult, Message, MessageSource, Position,
    },
    App, MessageContentView,
};
use ash_core::{Input, ItemId, ProjectId, SessionId};
use std::{collections::HashSet, future::Future, io::Write};

struct Printer<W> {
    output: W,
    printed: HashSet<ItemId>,
}
impl<W: Write> Printer<W> {
    fn text(&mut self, id: ItemId, text: &str) -> std::io::Result<()> {
        if self.printed.insert(id) {
            self.output.write_all(text.as_bytes())?;
            self.output.flush()?;
        }
        Ok(())
    }
}

/// Run against an already opened Item App and an existing project.
/// The caller owns App shutdown and supplies cancellation (for example Ctrl-C).
pub async fn run<W: Write>(
    app: &App,
    project: ProjectId,
    input: Input,
    output: W,
    cancel: impl Future<Output = std::io::Result<()>>,
) -> Result<()> {
    let session_id = SessionId::new();
    let model = app.list_models().await?.current;
    let branch_id = app
        .start_session(session_id, project, model, ItemId::new(), input)
        .await?;
    let scope = BranchScope {
        session_id,
        branch_id,
    };
    let opening = app.watch_session(scope).await?;
    let head = opening.snapshot().baseline.history_head;
    let mut watch = opening.start_after_snapshot();
    let mut printer = Printer {
        output,
        printed: HashSet::new(),
    };
    print_history(app, scope, head, &mut printer).await?;
    let drain = app.drain(scope.session_id);
    tokio::pin!(drain, cancel);
    loop {
        tokio::select! {
            result = &mut drain => { result?; break; }
            signal = &mut cancel => { app.stop(scope.session_id).await?; signal?; bail!("cancelled"); }
            delivery = watch.recv() => match delivery {
                Some(Delivery::Batch(batch)) => for event in batch.events.iter() {
                    if let Event::MessageAdded(message) | Event::MessageEnded(message) = event {
                        print_message(app, scope, message, &mut printer).await?;
                    }
                },
                Some(Delivery::Closed { reason, .. }) => bail!("session watch closed: {reason:?}"),
                None => bail!("session watch closed"),
            }
        }
    }
    // A drain can win the select before queued confirmations are consumed.
    // Read one fixed durable cut in order and let the shared printer deduplicate.
    let opening = app.watch_session(scope).await?;
    let head = opening.snapshot().baseline.history_head;
    drop(opening);
    print_history(app, scope, head, &mut printer).await?;
    writeln!(printer.output)?;
    let summary = app.read_session(scope.session_id).await?;
    match summary.last_result {
        Some(ExecutionResult::Failed(error)) => bail!("{}", error.public().1),
        Some(ExecutionResult::Cancelled) => bail!("execution did not complete"),
        Some(ExecutionResult::Done | ExecutionResult::MaxTokens) => {}
        None => bail!("execution finished without a result"),
    }
    eprintln!(
        "[usage: {} in / {} out tokens, {} ms]",
        summary.usage.input_tokens, summary.usage.output_tokens, summary.usage.generation_ms
    );
    Ok(())
}

async fn print_history<W: Write>(
    app: &App,
    scope: BranchScope,
    head: Option<Position>,
    printer: &mut Printer<W>,
) -> Result<()> {
    let mut direction = HistoryDirection::Recent;
    let mut pages = Vec::new();
    loop {
        let page = app
            .history(
                scope,
                HistoryRead {
                    cut: HistoryCut::Fixed(head),
                    direction,
                    limit: HISTORY_PAGE_LIMIT,
                },
            )
            .await?;
        let first = page.items.first().map(position);
        let more = page.more;
        pages.push(page.items);
        if !more {
            break;
        }
        direction = HistoryDirection::Before(first.context("history page has no continuation")?);
    }
    for item in pages.into_iter().rev().flatten() {
        if let HistoryItem::Message(message) = item {
            print_message(app, scope, &message, printer).await?;
        }
    }
    Ok(())
}

fn position(item: &HistoryItem) -> Position {
    match item {
        HistoryItem::Message(item) => item.item.position,
        HistoryItem::Error(item) => item.position,
        HistoryItem::Reasoning(item) => item.item.position,
        HistoryItem::Tool(item) => item.item.position,
        HistoryItem::Summary(item) => item.position,
        HistoryItem::Context(item) => item.position,
    }
}

async fn print_message<W: Write>(
    app: &App,
    scope: BranchScope,
    message: &Message,
    printer: &mut Printer<W>,
) -> Result<()> {
    if !matches!(message.source, MessageSource::Assistant { .. }) {
        return Ok(());
    }
    let mut text = String::new();
    let truncated = message.item.content.iter().any(|part| {
        matches!(
            part,
            MessageContentView::Text {
                truncated: true,
                ..
            }
        )
    });
    if truncated {
        let detail = app
            .item_detail(scope, message.item.id)
            .await?
            .context("message detail missing")?;
        let ItemDetail::Message(detail) = detail else {
            bail!("invalid message detail");
        };
        for part in detail.texts {
            text.push_str(&part.text);
        }
    } else {
        for part in &message.item.content {
            if let MessageContentView::Text { text: value, .. } = part {
                text.push_str(value);
            }
        }
    }
    printer.text(message.item.id, &text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason};
    use std::sync::Arc;
    struct Answer;
    impl ModelClient for Answer {
        fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("answer".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    #[tokio::test]
    async fn rejected_first_input_does_not_create_an_empty_session() {
        let (app, project) = App::session_fixture(Arc::new(Answer)).await.unwrap();
        let input = Input {
            content: vec![ash_core::Content::Text("part".into()); 65],
        };
        assert!(run(
            &app,
            project,
            input,
            std::io::sink(),
            std::future::pending()
        )
        .await
        .is_err());
        let catalog = app.open_catalog().await.unwrap();
        assert!(catalog.snapshot().sessions.is_empty());
        drop(catalog);
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn runs_in_memory_and_prints_confirmed_answer_once() {
        let (app, project) = App::session_fixture(Arc::new(Answer)).await.unwrap();
        let mut output = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run(
                &app,
                project,
                Input::user("hello"),
                &mut output,
                std::future::pending(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(output, b"answer\n");
        app.shutdown().await.unwrap();
    }
}
