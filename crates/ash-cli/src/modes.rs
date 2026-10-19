use crate::{Cli, Command};
use anyhow::Result;
use ash_app::{App, Change, Observed, Scope};
use ash_core::{Entry, EntryBody, EntryId, Item, SessionId, TurnResult};
use std::{collections::HashSet, io::Write, sync::Arc};
use tokio::io::AsyncBufReadExt;

pub async fn run(mut cli: Cli) -> Result<()> {
    let command = cli.command.take();
    let app = Arc::new(
        App::load(ash_app::AppConfig {
            data_dir: cli.data_dir.unwrap_or_else(ash_core::ash_data_dir),
            model: cli.model,
            profile: cli.profile,
            skill: cli.skill,
        })
        .await?,
    );
    let result = async {
        match command {
            Some(Command::Web { host, port }) => {
                let listener =
                    tokio::net::TcpListener::bind(ash_web::local_addr(&host, port)?).await?;
                println!("Ash web interface: http://{}", listener.local_addr()?);
                ash_web::serve(app.clone(), listener).await
            }
            Some(Command::Run { prompt, .. }) => run_print(app.clone(), prompt).await,
            None => unreachable!("no-argument help is handled before starting the host"),
        }
    }
    .await;
    let shutdown = app.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}
async fn run_print(app: Arc<App>, prompt: Option<String>) -> Result<()> {
    let input = match prompt {
        Some(prompt) => prompt,
        None => {
            let mut input = String::new();
            tokio::io::BufReader::new(tokio::io::stdin())
                .read_line(&mut input)
                .await?;
            input
        }
    };
    let project = app.create_project(std::env::current_dir()?, None).await?;
    let id = SessionId::new();
    app.create_session(id, project.id, None, None).await?;
    let mut observer = app.observer().await?;
    app.subscribe(observer.id(), 1, Scope::Session { session_id: id })
        .await?;
    app.send(id, EntryId::new(), input.into(), None).await?;
    let completion = app.drain(id);
    tokio::pin!(completion);
    let mut printed = HashSet::new();
    let mut output = std::io::stdout();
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
                    if let Change::Entry { view } = change.as_ref() {
                        let entry = &view.entry;
                        write_entry(entry, &mut output, &mut printed)?;
                    }
                },
                Some(Observed::Snapshot { .. }) => {},
                None => observing = false,
            },
        }
    }
    let mut entries = app.read_session(id).await?.entries;
    entries.sort_by_key(|view| view.entry.history_seq());
    for view in entries {
        write_entry(&view.entry, &mut output, &mut printed)?;
    }
    writeln!(output)?;
    let view = app.session(id).await?;
    if let Some(turn) = view.last_turn {
        match turn.result {
            Some(TurnResult::Failed(error)) => anyhow::bail!("{error}"),
            Some(TurnResult::Cancelled | TurnResult::Interrupted) => {
                anyhow::bail!("execution did not complete")
            }
            _ => {}
        }
    }
    eprintln!(
        "[usage: {} in / {} out tokens, {} ms]",
        view.usage.input_tokens, view.usage.output_tokens, view.usage.generation_ms
    );
    Ok(())
}
fn write_entry(
    entry: &Entry,
    output: &mut impl Write,
    printed: &mut HashSet<EntryId>,
) -> std::io::Result<()> {
    if let EntryBody::Output { items, .. } = &entry.body {
        if printed.insert(entry.id) {
            for text in items.iter().filter_map(Item::text) {
                output.write_all(text.as_bytes())?;
            }
            output.flush()?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prints_confirmed_outputs_once() {
        let entry = Entry {
            id: EntryId::new(),
            session_id: SessionId::new(),
            created_at: String::new(),
            discarded_at: None,
            body: EntryBody::Output {
                turn_id: ash_core::TurnId::new(),
                history_seq: ash_core::HistorySeq(1),
                items: vec![Item::Text("confirmed".into())],
            },
        };
        let mut output = Vec::new();
        let mut printed = HashSet::new();
        write_entry(&entry, &mut output, &mut printed).unwrap();
        write_entry(&entry, &mut output, &mut printed).unwrap();
        assert_eq!(output, b"confirmed");
    }
}
