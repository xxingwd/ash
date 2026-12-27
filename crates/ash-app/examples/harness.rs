//! Two trusted definitions share one App/Runtime, with explicit resources and no network.
//! Run with `cargo run -p ash-app --example harness`; all persisted data is temporary.
use ash_agent::{AgentConfig, Profile};
use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    define_tool, ItemId, ModelClient, ModelEvent, ModelId, ModelItem, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason, ToolCallId,
};
use std::sync::Arc;

struct OfflineModel;

impl ModelClient for OfflineModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert_eq!(request.tools.len(), 1);
        let expected = if request
            .context
            .current()
            .unwrap()
            .0
            .text()
            .starts_with("Inspect")
        {
            "inspect"
        } else {
            "summarize"
        };
        assert_eq!(request.tools[0].name, expected);
        let has_evidence = request.context.current().is_some_and(|(_, items)| {
            items.iter().any(
                |item| matches!(item.as_ref(), ModelItem::ToolCall(call) if call.result.is_ok()),
            )
        });
        let event = match request.tools.first() {
            Some(tool) if !has_evidence => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: tool.name.clone(),
                arguments: "{}".into(),
            },
            _ => ModelEvent::Text("Completed using the selected consumer's evidence.".into()),
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn definition(name: &str, tool: &str, instructions: &str) -> anyhow::Result<AgentConfig> {
    let profile = Profile::parse(
        name,
        &format!(
            "---\ndescription: {name} consumer\ntools: {tool}\nskills: []\nmcp_servers: []\n---\n{instructions}"
        ),
    )?;
    Ok(AgentConfig::new(
        ModelId::new("offline/model"),
        Some(profile),
        Some("Report only evidence obtained from the selected tool.".into()),
    ))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"offline": {"models": {
            "model": {"protocol": "openai", "context_window": 200000}
        }}}
    }))?)?
    .with_client("offline/model", Arc::new(OfflineModel))?;
    let inspect = define_tool(
        "inspect",
        "Inspect the supplied design",
        |_, _: serde_json::Value| async {
            Ok("Inspection evidence: the design has an explicit resource boundary.")
        },
    )?;
    let summarize = define_tool(
        "summarize",
        "Summarize the supplied facts",
        |_, _: serde_json::Value| async {
            Ok("Summary evidence: both definitions use one persistent Runtime.")
        },
    )?;
    // Tool/extension objects are runtime resources, not serialized definition fields.
    // Reopening this data directory requires explicitly injecting these resources again.
    let app = App::open_with_harness(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
        Harness::new().with_tools(vec![inspect, summarize]),
    )
    .await?;
    let project = app
        .create_project(directory.path().into(), Some("two consumers".into()))
        .await?;
    let consumers = [
        (
            SessionId::new(),
            definition("reviewer", "inspect", "Inspect before drawing conclusions.")?,
            "Inspect the design",
        ),
        (
            SessionId::new(),
            definition(
                "reporter",
                "summarize",
                "Summarize the observed facts concisely.",
            )?,
            "Summarize the facts",
        ),
    ];
    for (session, definition, task) in consumers {
        app.create_session_with_config(session, project.id, definition)
            .await?;
        let branch = app.read_session(session).await?.session.selected_branch_id;
        app.send(
            branch,
            ItemId::new(),
            task.into(),
            ash_core::InputMode::Followup,
        )
        .await?;
        app.drain(session).await?;
        let result = app.read_session(session).await?.last_result;
        anyhow::ensure!(
            result == Some(ash_app::session_publication::ExecutionResult::Done),
            "consumer failed {result:?}"
        );
        println!("{session} completed {task}");
    }
    app.shutdown().await?;
    Ok(())
}
