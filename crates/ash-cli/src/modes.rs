use crate::{input_history::InputHistory, Cli, Command};
use anyhow::Result;
use ash_core::{SessionEvent, TurnId, TurnResult};
use futures::StreamExt;
use owo_colors::OwoColorize;
use std::{io::Write, sync::Arc};
use tokio::io::AsyncBufReadExt;

pub async fn run(mut cli: Cli, updater: Option<cli_updater::Updater>) -> Result<()> {
    let command = cli.command.take();
    let app = Arc::new(
        ash_app::App::load(ash_app::AppConfig {
            model: cli.model,
            profile: cli.profile,
            skill: cli.skill,
            ..Default::default()
        })
        .await?,
    );
    let result = match command {
        Some(Command::Web { host, port }) => run_web(app.clone(), host, port).await,
        Some(Command::Run { prompt, .. }) => {
            let project = app.create_project(std::env::current_dir()?, None).await?;
            run_print(app.clone(), project, prompt).await
        }
        None => {
            let project = app.create_project(std::env::current_dir()?, None).await?;
            run_interactive(app.clone(), project, updater).await
        }
    };
    result.and(app.shutdown().await)
}

async fn run_web(app: Arc<ash_app::App>, host: String, port: u16) -> Result<()> {
    let address = ash_web::local_addr(&host, port)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("Ash web interface: http://{}", listener.local_addr()?);
    ash_web::serve(app, listener).await
}

async fn run_print(
    app: Arc<ash_app::App>,
    project: ash_app::Project,
    prompt: Option<String>,
) -> Result<()> {
    let input = if let Some(prompt) = prompt {
        prompt
    } else {
        let mut input = String::new();
        tokio::io::BufReader::new(tokio::io::stdin())
            .read_line(&mut input)
            .await?;
        input
    };
    let session = app.new_session(&project).await?;
    let mut events = session.events();
    let result = async {
        let submission = session.submit(input).await?;
        let completion = async {
            let turn = submission.wait().await?;
            app.drain(&session).await?;
            Ok::<_, anyhow::Error>(turn)
        };
        tokio::pin!(completion);
        let mut stdout = std::io::stdout();
        let mut printed = std::collections::HashMap::new();
        let completed = loop {
            tokio::select! {
                biased;
                event = events.next() => match event {
                    Some(Ok(event)) => print_event(event, &mut stdout, &mut printed)?,
                    Some(Err(error)) => tracing::warn!(%error, "session event receiver lagged"),
                    None => break completion.await?,
                },
                result = &mut completion => break result?,
            }
        };
        let history = session.history().await?;
        for turn in history.conversation.turns() {
            write_turn(turn, &mut stdout, printed.entry(turn.id).or_default())?;
            if let TurnResult::Failed(error) = &turn.result {
                anyhow::bail!("{error}");
            }
        }
        if let TurnResult::Failed(error) = &completed.result {
            anyhow::bail!("{error}");
        }
        let stats = history.snapshot.stats;
        eprintln!(
            "[usage: {} in / {} out tokens, {} tools, {} ms]",
            stats.usage.input_tokens,
            stats.usage.output_tokens,
            stats.completed_tool_calls,
            stats.usage.generation_ms
        );
        Ok(())
    }
    .await;
    result
}

#[derive(Default)]
struct PrintedTurn {
    steps: usize,
    finished: bool,
}

fn print_event(
    event: SessionEvent,
    output: &mut impl Write,
    printed: &mut std::collections::HashMap<TurnId, PrintedTurn>,
) -> std::io::Result<()> {
    match event {
        SessionEvent::StepCommitted {
            turn_id,
            step,
            index,
        } => {
            let cursor = printed.entry(turn_id).or_default();
            if !cursor.finished && index == cursor.steps {
                write_step(&step, output)?;
                cursor.steps += 1;
            }
        }
        SessionEvent::ToolStarted { name, .. } => {
            eprintln!("{}", format!("[tool: {name}]").cyan());
        }
        SessionEvent::ToolFinished {
            result: Err(error), ..
        } => {
            eprintln!("{}", format!("[error: {error}]").red());
        }
        SessionEvent::Finished { turn, .. } => {
            write_turn(&turn, output, printed.entry(turn.id).or_default())?;
        }
        SessionEvent::Discarded {
            error: Some(error), ..
        } => {
            eprintln!("{}", format!("[error: {error}]").red());
        }
        _ => {}
    }
    Ok(())
}

fn write_step(step: &ash_core::Step, output: &mut impl Write) -> std::io::Result<()> {
    for text in step.items.iter().filter_map(ash_core::Item::text) {
        output.write_all(text.as_bytes())?;
    }
    output.flush()
}

fn write_turn(
    turn: &ash_core::Turn,
    output: &mut impl Write,
    printed: &mut PrintedTurn,
) -> std::io::Result<()> {
    if printed.finished {
        return Ok(());
    }
    for step in turn.steps.iter().skip(printed.steps) {
        write_step(step, output)?;
        printed.steps += 1;
    }
    writeln!(output)?;
    output.flush()?;
    printed.finished = true;
    Ok(())
}

async fn run_interactive(
    app: Arc<ash_app::App>,
    project: ash_app::Project,
    updater: Option<cli_updater::Updater>,
) -> Result<()> {
    let session = app.new_session(&project).await?;
    let catalog = app.catalog();
    let model = session.configuration().await?.model;
    let selected = catalog.resolve(model.as_str())?;
    let history = InputHistory::default();
    let tui = ash_tui::App::new(selected.protocol, selected.name, project.directory.clone())
        .with_provider(selected.provider)
        .with_input_history(history.load().await?)
        .with_updater(updater);
    tui.run(
        session,
        app,
        project,
        Arc::new(move |input| {
            let history = history.clone();
            Box::pin(async move { history.append(&input).await })
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn print_output_ignores_retry_previews_and_recovers_missed_steps_once() {
        use ash_core::{Input, Item, Step, StopReason, Turn};
        use std::sync::Arc;
        let id = TurnId::new();
        let step = Arc::new(Step {
            items: vec![Item::Text("final".into())],
        });
        let mut output = Vec::new();
        let mut printed = std::collections::HashMap::new();
        print_event(
            SessionEvent::Text {
                turn_id: id,
                text: "discarded".into(),
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        print_event(
            SessionEvent::Retrying { turn_id: id },
            &mut output,
            &mut printed,
        )
        .unwrap();
        assert!(output.is_empty());
        print_event(
            SessionEvent::StepCommitted {
                turn_id: id,
                index: 0,
                step: Arc::clone(&step),
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        let turn = Arc::new(Turn {
            id,
            input: Input::user("question").into(),
            steps: vec![
                step,
                Arc::new(Step {
                    items: vec![Item::Text(" tail".into())],
                }),
            ],
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: Default::default(),
        });
        print_event(
            SessionEvent::Finished {
                turn: Arc::clone(&turn),
                summary: None,
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        write_turn(&turn, &mut output, printed.entry(turn.id).or_default()).unwrap();
        assert_eq!(printed[&turn.id].steps, 2);
        assert!(printed[&turn.id].finished);
        let followup = TurnId::new();
        print_event(
            SessionEvent::StepCommitted {
                turn_id: followup,
                index: 0,
                step: Arc::new(Step {
                    items: vec![Item::Text("followup".into())],
                }),
            },
            &mut output,
            &mut printed,
        )
        .unwrap();
        assert_eq!(String::from_utf8(output).unwrap(), "final tail\nfollowup");
        assert_eq!(printed[&followup].steps, 1);
        assert!(!printed[&followup].finished);
    }
}
