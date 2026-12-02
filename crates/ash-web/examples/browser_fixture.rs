//! A real host with SQLite and the production RPC router; only the model is deterministic.
use ash_app::{App, AppConfig, Models};
use ash_core::{
    BranchId, ItemId, ModelClient, ModelEvent, ModelItem, ModelRequest, ModelStream, ModelUsage,
    ProtocolError, SessionId, StopReason, ToolCallId, TurnCursor,
};
use futures::StreamExt;
use std::{path::PathBuf, sync::Arc, time::Duration};

struct FixtureModel {
    read_path: PathBuf,
}
impl ModelClient for FixtureModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (text, calls) = request.context.current().map_or_else(
            || (String::new(), 0),
            |(input, items)| {
                (
                    input.text(),
                    items
                        .iter()
                        .filter(|item| matches!(item.as_ref(), ModelItem::ToolCall(_)))
                        .count(),
                )
            },
        );
        if text == "fail" {
            return Err(ProtocolError::Upstream {
                status: 400,
                message: "fixture failure".into(),
            });
        }
        if text == "hold" {
            let mut events = vec![
                ModelEvent::Reasoning("A held reasoning stream for cancellation.".into()),
                ModelEvent::Text("Held prefix 😀 selection remains stable. ".into()),
            ];
            events.extend((0..40).map(|index| ModelEvent::Text(format!("stream-{index:02} 😀 "))));
            let prefix = futures::stream::unfold(events.into_iter(), |mut events| async move {
                let event = events.next()?;
                tokio::time::sleep(Duration::from_millis(150)).await;
                Some((Ok(event), events))
            });
            return Ok(Box::pin(prefix.chain(futures::stream::pending())));
        }
        let mut events = Vec::new();
        if text == "process long" && calls < 120 {
            events.push(ModelEvent::Reasoning(format!(
                "Inspecting fixture batch {}. ",
                calls / 10 + 1
            )));
            for index in calls..calls + 10 {
                events.push(ModelEvent::ToolCall {
                    id: ToolCallId::from_provider(format!("fixture-read-{index}")),
                    name: "read".into(),
                    arguments: serde_json::json!({"path": self.read_path}).to_string(),
                });
            }
        } else {
            let output = if text == "process long" {
                "Long fixture finished: all reads complete. 😀".to_string()
            } else {
                format!("Fixture reply: {text} 😀")
            };
            events.push(ModelEvent::Reasoning(
                "Checking the deterministic fixture. ".into(),
            ));
            events.extend(
                output
                    .chars()
                    .collect::<Vec<_>>()
                    .chunks(4)
                    .map(|chunk| ModelEvent::Text(chunk.iter().collect())),
            );
        }
        events.push(ModelEvent::Usage(ModelUsage {
            input_tokens: Some(120),
            output_tokens: Some(48),
            reasoning_tokens: Some(12),
            complete: true,
            ..Default::default()
        }));
        events.push(ModelEvent::Stop(StopReason::EndTurn));
        let delay = if text.starts_with("history seed ") {
            2
        } else if text == "process long" {
            25
        } else {
            80
        };
        Ok(Box::pin(futures::stream::unfold(
            (events.into_iter(), delay),
            |(mut events, delay)| async move {
                let event = events.next()?;
                tokio::time::sleep(Duration::from_millis(delay)).await;
                Some((Ok(event), (events, delay)))
            },
        )))
    }
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::Builder::new().prefix("ash-browser-").tempdir()?;
    let project_dir = directory.path().join("workspace");
    let data_dir = directory.path().join("data");
    std::fs::create_dir_all(&project_dir)?;
    std::fs::create_dir_all(&data_dir)?;
    std::fs::write(
        project_dir.join("README.md"),
        "# Browser fixture\n\nReal filesystem preview.\n",
    )?;
    let config = serde_json::json!({"providers":{"fixture":{"api_key":"fixture-secret","models":{"coding":{"protocol":"openai","context_window":131072}}}}});
    let models = Models::from_config(serde_json::from_value(config.clone())?)?.with_client(
        "fixture/coding",
        Arc::new(FixtureModel {
            read_path: project_dir.join("README.md"),
        }),
    )?;
    let app = Arc::new(
        App::open(
            AppConfig {
                data_dir: data_dir.clone(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await?,
    );
    std::fs::write(data_dir.join("model.yaml"), serde_json::to_vec(&config)?)?;
    let project = app
        .create_project(project_dir.clone(), Some("Browser fixture".into()))
        .await?;
    let session = SessionId::new();
    app.create_session(session, project.id, None, None).await?;
    for index in 0..36 {
        app.followup(
            app.session(session).await?.session.selected_branch_id,
            ItemId::new(),
            format!("history seed {index:02}").into(),
            None,
        )
        .await?;
        app.drain(session).await?;
    }
    if std::env::var_os("ASH_WEB_FIXTURE_DEBUG").is_some() {
        let original = app.session(session).await?.session.selected_branch_id;
        let finalized = app.export_history(session).await?;
        let prior_turn = finalized.last().expect("fixture history").0.id;
        app.followup(original, ItemId::new(), "process long".into(), None)
            .await?;
        app.drain(session).await?;
        let revision = app.session(session).await?.session.revision;
        let changed = app
            .fork(
                session,
                BranchId::new(),
                Some(TurnCursor::EndOfTurn {
                    turn_id: prior_turn,
                }),
                revision,
            )
            .await?;
        assert!(!changed.branches.is_empty());
    }
    let port = std::env::var("ASH_WEB_FIXTURE_PORT").unwrap_or_else(|_| "8092".into());
    let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await?;
    println!(
        "{}",
        serde_json::json!({"url":format!("http://{}",listener.local_addr()?),"project":project_dir,"project_id":project.id,"session_id":session})
    );
    let result = ash_web::serve(app.clone(), listener).await;
    app.shutdown().await?;
    result
}
