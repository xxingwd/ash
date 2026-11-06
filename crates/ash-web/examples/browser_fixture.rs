//! A real host with SQLite and the production RPC router; only the model is deterministic.
use ash_app::{App, AppConfig, Models};
use ash_core::{
    MessageId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason,
};
use std::{sync::Arc, time::Duration};

struct FixtureModel;
impl ModelClient for FixtureModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let text = request
            .context
            .current()
            .map(|(input, _)| input.text())
            .unwrap_or_default();
        if text == "fail" {
            return Err(ProtocolError::Upstream {
                status: 400,
                message: "fixture failure".into(),
            });
        }
        if text == "hold" {
            return Ok(Box::pin(futures::stream::pending()));
        }
        let output = format!("Fixture reply: {text}");
        let mut events = output
            .chars()
            .collect::<Vec<_>>()
            .chunks(8)
            .map(|chunk| ModelEvent::Text(chunk.iter().collect()))
            .collect::<Vec<_>>();
        events.push(ModelEvent::Stop(StopReason::EndTurn));
        Ok(Box::pin(futures::stream::unfold(
            events.into_iter(),
            |mut events| async move {
                let event = events.next()?;
                tokio::time::sleep(Duration::from_millis(60)).await;
                Some((Ok(event), events))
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
    let models = Models::from_config(serde_json::from_value(config.clone())?)?
        .with_client("fixture/coding", Arc::new(FixtureModel))?;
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
    app.followup(
        app.session(session).await?.session.selected_branch_id,
        MessageId::new(),
        "browser fixture history".into(),
        None,
    )
    .await?;
    app.drain(session).await?;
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
