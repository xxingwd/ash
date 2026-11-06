use crate::{Cli, Command};
use anyhow::Result;
use ash_app::{App, Change, MessageUpdate, Observed, PartOperation, Scope};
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
    app.followup(
        app.session(id).await?.session.selected_branch_id,
        MessageId::new(),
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
                    if let Change::MessageUpdate { update } = change.as_ref() {
                        let parts = confirmed_parts(update, &printer.printed);
                        if !parts.is_empty() {
                            let text = app.confirmed_text(update.message_id, parts).await?;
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
    for message in app.export_history(id).await? {
        printer.message(&message)?;
    }
    writeln!(printer.output)?;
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
fn confirmed_parts(update: &MessageUpdate, printed: &HashSet<PartId>) -> Vec<PartId> {
    update
        .operations
        .iter()
        .flat_map(|operation| match operation {
            PartOperation::Confirm { part_ids } => part_ids.as_slice(),
            _ => &[],
        })
        .copied()
        .filter(|id| !printed.contains(id))
        .collect()
}

struct Printer<W> {
    output: W,
    printed: HashSet<PartId>,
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
        parts: impl IntoIterator<Item = (PartId, &'a str)>,
    ) -> std::io::Result<()> {
        for (id, text) in parts {
            if self.printed.insert(id) {
                self.output.write_all(text.as_bytes())?;
            }
        }
        self.output.flush()
    }
    fn message(&mut self, message: &Message) -> std::io::Result<()> {
        if message.role() != Role::Assistant {
            return Ok(());
        }
        self.text(message.parts.iter().filter_map(|part| match &part.body {
            PartBody::Text { text } => Some((part.id, text.as_str())),
            _ => None,
        }))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmed_unprinted_parts_trigger_text_reads() {
        let part = ash_core::Part::text("temporary");
        let mut update = MessageUpdate {
            session_id: SessionId::new(),
            message_id: MessageId::new(),
            state: None,
            overview: None,
            parts: vec![],
            operations: vec![
                PartOperation::Append {
                    part_id: part.id,
                    offset: ash_app::Utf16Units(0),
                    text: "delta".into(),
                },
                PartOperation::FinishReasoning {
                    part_id: part.id,
                    elapsed_seconds: 1,
                },
                PartOperation::StartTool {
                    part_id: part.id,
                    preview: Default::default(),
                },
            ],
        };
        assert!(confirmed_parts(&update, &HashSet::new()).is_empty());
        update.operations.push(PartOperation::Confirm {
            part_ids: vec![part.id],
        });
        assert_eq!(confirmed_parts(&update, &HashSet::new()), vec![part.id]);
        assert!(confirmed_parts(&update, &HashSet::from([part.id])).is_empty());
    }
    #[test]
    fn incremental_confirmation_prints_each_part_once() {
        let first = PartId::new();
        let next = PartId::new();
        let mut printer = Printer::new(Vec::new());
        printer.text([(first, "answer")]).unwrap();
        printer.text([(first, "answer"), (next, "\n")]).unwrap();
        assert_eq!(printer.output, b"answer\n");
    }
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
        let mut printer = Printer::new(Vec::new());
        message
            .confirm(vec![ash_core::Part::text("confirmed")], Default::default())
            .unwrap();
        printer.message(&message).unwrap();
        message
            .confirm(vec![ash_core::Part::text(" next")], Default::default())
            .unwrap();
        printer.message(&message).unwrap();
        printer.message(&message).unwrap();
        assert_eq!(printer.output, b"confirmed next");
    }
}
