use crate::{Cli, Command};
use anyhow::Result;
use ash_app::{App, Change, Observed, Scope};
use ash_core::{Message, MessageId, MessageResult, PartBody, PartId, Role, SessionId};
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
    app.send(
        app.session(id).await?.session.selected_branch_id,
        MessageId::new(),
        input,
        None,
    )
    .await?;
    let completion = app.drain(id);
    tokio::pin!(completion);
    let mut printed = HashSet::new();
    let mut summaries = HashSet::new();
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
                    if let Change::MessageUpsert { message } = change.as_ref() {
                        // Print durable parts only; temporary retries may be replaced.
                        let confirmed = app.message(message.id).await?;
                        write_message(&confirmed, &mut output, &mut printed, &mut summaries)?;
                    }
                },
                Some(Observed::Snapshot { .. }) => {},
                None => observing = false,
            },
        }
    }
    for message in app.read_session(id).await?.messages {
        write_message(&message, &mut output, &mut printed, &mut summaries)?;
    }
    writeln!(output)?;
    let view = app.session(id).await?;
    match view.last_result {
        Some(MessageResult::Failed(error)) => anyhow::bail!("{error}"),
        Some(MessageResult::Cancelled | MessageResult::Interrupted) => {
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
fn write_message(
    message: &Message,
    output: &mut impl Write,
    printed: &mut HashSet<PartId>,
    summaries: &mut HashSet<MessageId>,
) -> std::io::Result<()> {
    if message.role() == Role::Assistant {
        for part in &message.parts {
            if let PartBody::Text { text } = &part.body {
                if printed.insert(part.id) {
                    output.write_all(text.as_bytes())?;
                }
            }
        }
        if let Some(changes) = &message.changes {
            if summaries.insert(message.id) {
                let text = message
                    .parts
                    .iter()
                    .rev()
                    .find_map(|part| match &part.body {
                        PartBody::Text { text } => Some(text.as_str()),
                        _ => None,
                    });
                if !text.is_some_and(|text| text.ends_with('\n')) {
                    writeln!(output)?;
                }
                writeln!(
                    output,
                    "{} files +{} -{}",
                    changes.total, changes.added, changes.deleted
                )?;
            }
        }
        output.flush()?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prints_confirmed_parts_once_as_a_message_grows() {
        let branch_id = ash_core::BranchId::new();
        let mut branch = ash_core::Branch::root(branch_id, SessionId::new());
        let mut input = Message::input(
            MessageId::new(),
            branch.session_id,
            branch_id,
            "question".into(),
            ash_core::QueueOrder(1),
            String::new(),
        );
        let mut message = branch
            .claim(&mut input, MessageId::new(), String::new())
            .unwrap();
        let mut output = Vec::new();
        let mut printed = HashSet::new();
        let mut summaries = HashSet::new();
        message
            .confirm(vec![ash_core::Part::text("confirmed")], Default::default())
            .unwrap();
        write_message(&message, &mut output, &mut printed, &mut summaries).unwrap();
        message
            .confirm(vec![ash_core::Part::text(" next")], Default::default())
            .unwrap();
        write_message(&message, &mut output, &mut printed, &mut summaries).unwrap();
        write_message(&message, &mut output, &mut printed, &mut summaries).unwrap();
        assert_eq!(output, b"confirmed next");
        message.changes = ash_core::FileChanges::summarize(
            vec![ash_core::FileChange {
                path: "a.txt".into(),
                previous_path: None,
                status: ash_core::FileChangeStatus::Modified,
                stats: ash_core::FileChangeStats::Lines {
                    added: 2,
                    deleted: 1,
                },
            }],
            500,
        );
        write_message(&message, &mut output, &mut printed, &mut summaries).unwrap();
        write_message(&message, &mut output, &mut printed, &mut summaries).unwrap();
        assert_eq!(output, b"confirmed next\n1 files +2 -1\n");
    }
}
