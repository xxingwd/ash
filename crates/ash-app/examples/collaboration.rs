//! Run with `cargo run -p ash-app --example collaboration` (isolated temp SQLite, no network).
//! The program is a trusted host acting on behalf of its root Session, not a model tool.
use ash_app::{AgentMessage, App, AppConfig, ChildRequest, ChildSource, Models};
use ash_core::{
    ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason,
};
use std::sync::Arc;

struct DemoModel {
    started: tokio::sync::Notify,
    release: Arc<tokio::sync::Notify>,
}
impl ModelClient for DemoModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        use futures::StreamExt;
        let owner = request
            .context
            .current()
            .is_some_and(|(input, _)| input.text() == "Compare two approaches");
        let release = self.release.clone();
        if owner {
            self.started.notify_one();
        }
        Ok(Box::pin(
            futures::stream::once(async move {
                if owner {
                    release.notified().await;
                }
                Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(4),
                    output_tokens: Some(1),
                    complete: true,
                    ..Default::default()
                }))
            })
            .chain(futures::stream::iter([
                Ok(ModelEvent::Text("checked the supplied task".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])),
        ))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let model = Arc::new(DemoModel {
        started: Default::default(),
        release: Default::default(),
    });
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"demo": {"models": {"model": {"protocol": "openai", "context_window": 200000}}}}
    }))?)?.with_client("demo/model", model.clone())?;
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
    let item = ItemId::new();
    let branch_id = app
        .start_session(
            owner,
            project.id,
            "demo/model".into(),
            item,
            "Compare two approaches".into(),
        )
        .await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), model.started.notified()).await?;
    let source = ChildSource {
        scope: ash_app::session_publication::BranchScope {
            session_id: owner,
            branch_id,
        },
        item,
    };
    let request = |name: &str, input: &str| ChildRequest {
        source,
        name: name.into(),
        input: input.into(),
        child: SessionId::new(),
        input_item: ItemId::new(),
        workspace: None,
    };
    let first = request("left", "Inspect approach A");
    let (left, right) = tokio::try_join!(
        app.create_child(first.clone()),
        app.create_child(request("right", "Inspect approach B")),
    )?;
    assert_eq!(app.create_child(first).await?, left);
    app.send_agent_message(AgentMessage {
        source,
        target: left.scope,
        input_item: ItemId::new(),
        input: "Summarize the comparison".into(),
    })
    .await?;
    model.release.notify_one();
    app.drain(owner).await?;
    for child in [left, right] {
        let view = app.read_session(child.scope.session_id).await?;
        println!(
            "{} {} {:?}",
            view.session.id, view.session.name, view.last_result
        );
    }
    app.shutdown().await?;
    Ok(())
}
