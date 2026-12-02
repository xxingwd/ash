use crate::Command;
use anyhow::Result;
use ash_app::{App, AppConfig, Change, Observed, Scope};
use ash_core::{
    Item, ItemBody, ItemId, MessageContent, MessageSource, SessionId, TurnId, TurnResult,
};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    sync::Arc,
};
use tokio::io::AsyncBufReadExt;

pub async fn run(command: Command, config: AppConfig) -> Result<()> {
    let app = Arc::new(App::load(config).await?);
    let result = async {
        match command {
            Command::Web { host, port } => {
                let listener =
                    tokio::net::TcpListener::bind(ash_web::local_addr(&host, port)?).await?;
                println!("Ash web interface: http://{}", listener.local_addr()?);
                ash_web::serve(app.clone(), listener).await
            }
            Command::Run { prompt, .. } => run_print(app.clone(), prompt).await,
        }
    }
    .await;
    let shutdown = app.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}
async fn read_prompt_line() -> Result<String> {
    let mut input = String::new();
    tokio::io::BufReader::new(tokio::io::stdin())
        .read_line(&mut input)
        .await?;
    if input.ends_with('\n') {
        input.pop();
        if input.ends_with('\r') {
            input.pop();
        }
    }
    Ok(input)
}
async fn run_print(app: Arc<App>, prompt: Option<String>) -> Result<()> {
    let input = match prompt {
        Some(prompt) => prompt,
        None => read_prompt_line().await?,
    };
    let input = ash_core::Input::from(input);
    input.validate()?;
    let project = app.create_project(std::env::current_dir()?, None).await?;
    let id = SessionId::new();
    let model = app.models(None).await?.current;
    app.start_session(id, project.id, model, ItemId::new(), input)
        .await?;
    let mut observer = app.observer().await?;
    app.subscribe(observer.id(), Scope::Session { session_id: id })
        .await?;
    let mut printer = Printer::new(std::io::stdout());
    let mut cursors = HashMap::new();
    // Register first, then establish an ordered baseline. Hints arriving during
    // the read remain queued and are deduplicated against this baseline.
    print_history(&app, id, &mut cursors, &mut printer).await?;
    let completion = app.drain(id);
    tokio::pin!(completion);
    let mut observing = true;
    loop {
        tokio::select! {
            result = &mut completion => {
                result?;
                break;
            },
            _ = tokio::signal::ctrl_c() => {
                app.stop(id).await?;
                anyhow::bail!("cancelled");
            },
            event = observer.recv(), if observing => match event {
                Some(Observed::Change { change, .. }) => {
                    if let Change::ItemsChanged { session_id, turn_id, .. } = change.as_ref() {
                        if *session_id == id {
                            print_confirmed(&app, id, *turn_id, &mut cursors, &mut printer).await?;
                        }
                    }
                },
                Some(Observed::Closed { .. }) => observing = false,
                None => observing = false,
            },
        }
    }
    print_history(&app, id, &mut cursors, &mut printer).await?;
    writeln!(printer.output)?;
    let view = app.session(id).await?;
    match view.last_result {
        Some(TurnResult::Failed(error)) => anyhow::bail!("{error}"),
        Some(TurnResult::Cancelled | TurnResult::Interrupted) => {
            anyhow::bail!("execution did not complete")
        }
        _ => {}
    }
    eprintln!(
        "[usage: {} in / {} out tokens, {} ms]",
        view.usage.input_tokens, view.usage.output_tokens, view.usage.generation_ms
    );
    Ok(())
}
async fn print_history<W: Write>(
    app: &App,
    session: SessionId,
    cursors: &mut HashMap<TurnId, u64>,
    printer: &mut Printer<W>,
) -> Result<()> {
    for (_, items) in app.export_history(session).await? {
        for item in &items {
            printer.item(item)?;
            if matches!(
                &item.body,
                ItemBody::Message {
                    source: MessageSource::Assistant,
                    ..
                }
            ) {
                cursors
                    .entry(item.turn_id)
                    .and_modify(|position| *position = (*position).max(item.position))
                    .or_insert(item.position);
            }
        }
    }
    Ok(())
}

async fn print_confirmed<W: Write>(
    app: &App,
    session: SessionId,
    turn: TurnId,
    cursors: &mut HashMap<TurnId, u64>,
    printer: &mut Printer<W>,
) -> Result<()> {
    loop {
        let text = app
            .confirmed_text_since(session, turn, cursors.get(&turn).copied())
            .await?;
        if text.is_empty() {
            return Ok(());
        }
        printer.text(text.iter().map(|(_, id, text)| (*id, text.as_str())))?;
        if let Some((last, _, _)) = text.last() {
            cursors.insert(turn, *last);
        }
        if text.len() < 256 {
            return Ok(());
        }
    }
}
struct Printer<W> {
    output: W,
    printed: HashSet<ItemId>,
}
impl<W: Write> Printer<W> {
    fn new(output: W) -> Self {
        Self {
            output,
            printed: HashSet::new(),
        }
    }
    fn text<'a>(
        &mut self,
        parts: impl IntoIterator<Item = (ItemId, &'a str)>,
    ) -> std::io::Result<()> {
        for (id, text) in parts {
            if self.printed.insert(id) {
                self.output.write_all(text.as_bytes())?;
            }
        }
        self.output.flush()
    }
    fn item(&mut self, item: &Item) -> std::io::Result<()> {
        let ItemBody::Message {
            source: MessageSource::Assistant,
            content,
            ..
        } = &item.body
        else {
            return Ok(());
        };
        if self.printed.insert(item.id) {
            for value in content {
                if let MessageContent::Text { text } = value {
                    self.output.write_all(text.as_bytes())?;
                }
            }
            self.output.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(source: MessageSource, text: &str) -> Item {
        Item {
            id: ItemId::new(),
            session_id: SessionId::new(),
            turn_id: TurnId::new(),
            position: 0,
            provider: None,
            body: ItemBody::Message {
                source,
                content: vec![MessageContent::Text { text: text.into() }],
                submission: None,
                reply_to: None,
            },
        }
    }

    #[test]
    fn incremental_confirmation_prints_each_item_once() {
        let first = ItemId::new();
        let next = ItemId::new();
        let mut printer = Printer::new(Vec::new());
        printer.text([(first, "answer")]).unwrap();
        printer.text([(first, "answer"), (next, "\n")]).unwrap();
        assert_eq!(printer.output, b"answer\n");
    }

    #[test]
    fn baseline_and_late_hints_preserve_confirmed_order() {
        let first = item(MessageSource::Assistant, "first");
        let second = item(MessageSource::Assistant, " second");
        let mut printer = Printer::new(Vec::new());
        // The first hint was missed before subscription; the ordered baseline
        // sees it before a later hint asks for all confirmed positions.
        printer.item(&first).unwrap();
        printer
            .text([(first.id, "first"), (second.id, " second")])
            .unwrap();
        printer.item(&first).unwrap();
        printer.item(&second).unwrap();
        assert_eq!(printer.output, b"first second");
    }

    #[test]
    fn history_prints_confirmed_assistant_items_once() {
        let user = item(MessageSource::User, "question");
        let first = item(MessageSource::Assistant, "confirmed");
        let next = item(MessageSource::Assistant, " next");
        let mut printer = Printer::new(Vec::new());
        printer.item(&user).unwrap();
        printer.item(&first).unwrap();
        printer.item(&next).unwrap();
        printer.item(&first).unwrap();
        assert_eq!(printer.output, b"confirmed next");
    }
}
