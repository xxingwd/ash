//! Run with `cargo run -p ash-app --example collaboration` (isolated temp SQLite, no network).
//! The program is a trusted host acting on behalf of its root Session, not a model tool.
use ash_app::{
    AgentProfile, AgentTask, App, AppConfig, CreateAgent, Models, OperationId, WaitAgents,
};
use ash_core::{
    CancellationToken, MessageId, ModelClient, ModelEvent, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason,
};
use std::sync::Arc;

struct DemoModel;
impl ModelClient for DemoModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        if request
            .context
            .current()
            .is_some_and(|(input, _)| input.text() == "hold")
        {
            return Ok(Box::pin(futures::stream::pending()));
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("checked the supplied task".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"demo": {"models": {"model": {"protocol": "openai", "context_window": 200000}}}}
    }))?)?.with_client("demo/model", Arc::new(DemoModel))?;
    let app = App::open(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await?;
    let project = app
        .create_project(directory.path().into(), Some("isolated demo".into()))
        .await?;
    let owner = SessionId::new();
    app.create_session(owner, project.id, None, None).await?;
    let source = MessageId::new();
    let branch = app.session(owner).await?.session.selected_branch_id;
    // A real persisted user input supplies provenance without starting a coordinator execution.
    app.inject(branch, source, "Compare two approaches".into(), None)
        .await?;
    let host = app.collaboration(owner, source).await?;
    let request = |name: &str, input: &str| CreateAgent {
        name: name.into(),
        input: input.into(),
        profile: Some(AgentProfile::Explore),
        request_id: None,
    };
    let operation = OperationId::new();
    let (left, right) = tokio::try_join!(
        host.create(operation, request("left", "Inspect approach A")),
        host.create(OperationId::new(), request("right", "Inspect approach B")),
    )?;
    assert_eq!(
        host.create(operation, request("left", "Inspect approach A"))
            .await?,
        left
    );
    let ready = host
        .wait(
            WaitAgents {
                agent_ids: Some(vec![left.agent_id, right.agent_id]),
                timeout: Some(30),
            },
            CancellationToken::new(),
        )
        .await?;
    println!("first readiness: {:?}", ready.reason);
    app.drain(owner).await?;
    host.followup(
        OperationId::new(),
        left.agent_id,
        AgentTask {
            input: "Summarize the comparison".into(),
            request_id: None,
        },
    )
    .await?;
    app.drain(owner).await?;
    for view in host.list().await? {
        println!(
            "{} {} {:?}",
            view.session.id, view.session.name, view.last_result
        );
    }
    let held = host
        .create(OperationId::new(), request("held", "hold"))
        .await?;
    host.interrupt(OperationId::new(), held.agent_id).await?;
    assert!(app
        .session(held.agent_id)
        .await?
        .active_message_id
        .is_none());
    app.shutdown().await?;
    Ok(())
}
