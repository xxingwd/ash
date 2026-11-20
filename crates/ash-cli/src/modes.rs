use crate::Command;
use anyhow::Result;
use ash_app::{
    App, AppConfig, Change, ItemDurability, ItemPreview, ItemUpdate, MessageSourcePreview,
    Observed, Scope,
};
use ash_core::{Item, ItemBody, ItemId, MessageContent, MessageSource, SessionId, TurnResult};
use std::{collections::HashSet, io::Write, sync::Arc};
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
    app.create_session(id, project.id, None, None).await?;
    let mut observer = app.observer().await?;
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await?;
    app.followup(
        app.session(id).await?.session.selected_branch_id,
        ItemId::new(),
        input,
        None,
    )
    .await?;
    let completion = app.drain(id);
    tokio::pin!(completion);
    let mut printer = Printer::new(std::io::stdout());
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
                    if let Change::ItemUpdate { update } = change.as_ref() {
                        if let Some(item) = confirmed_item(update, &printer.printed) {
                            let text = app.confirmed_text(update.turn_id, vec![item]).await?;
                            printer.text(text.iter().map(|(id, text)| (*id, text.as_str())))?;
                        }
                    }
                },
                Some(Observed::Snapshot { .. } | Observed::Page { .. }) => {},
                Some(Observed::Closed { .. }) => observing = false,
                None => observing = false,
            },
        }
    }
    for (_, items) in app.export_history(id).await? {
        for item in &items {
            printer.item(item)?;
        }
    }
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
fn confirmed_item(update: &ItemUpdate, printed: &HashSet<ItemId>) -> Option<ItemId> {
    let item = &update.item;
    (item.durability == ItemDurability::Confirmed
        && matches!(
            &item.body,
            ItemPreview::Message {
                source: MessageSourcePreview::Assistant,
                ..
            }
        )
        && !printed.contains(&item.id))
    .then_some(item.id)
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
    use ash_app::{ItemOverview, MessageContentView};
    use ash_core::TurnId;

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
    fn only_confirmed_unprinted_assistant_items_trigger_text_reads() {
        let item = item(MessageSource::Assistant, "answer");
        let mut update = ItemUpdate {
            session_id: item.session_id,
            turn_id: item.turn_id,
            item: ItemOverview {
                id: item.id,
                turn_id: item.turn_id,
                position: 0,
                durability: ItemDurability::Temporary,
                body: ItemPreview::Message {
                    source: MessageSourcePreview::Assistant,
                    content: vec![MessageContentView::Text {
                        text: "answer".into(),
                        truncated: false,
                    }],
                    submission: None,
                    reply_to: None,
                    has_detail: false,
                },
            },
        };
        assert_eq!(confirmed_item(&update, &HashSet::new()), None);
        update.item.durability = ItemDurability::Confirmed;
        assert_eq!(confirmed_item(&update, &HashSet::new()), Some(item.id));
        assert_eq!(confirmed_item(&update, &HashSet::from([item.id])), None);
        if let ItemPreview::Message { source, .. } = &mut update.item.body {
            *source = MessageSourcePreview::User;
        }
        assert_eq!(confirmed_item(&update, &HashSet::new()), None);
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
