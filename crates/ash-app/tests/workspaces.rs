use ash_app::{App, AppConfig, Models};
use ash_core::{ItemId, ModelClient, ModelRequest, ModelStream, ProtocolError, SessionId};
use std::sync::Arc;
async fn open(data: &std::path::Path, model: Arc<dyn ModelClient>) -> App {
    let models=Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"test":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("test/model",model).unwrap();
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap()
}
use ash_core::{ModelEvent, StopReason};
use std::sync::Mutex;
#[derive(Default)]
struct Recorder(Mutex<Vec<ModelRequest>>);
impl ModelClient for Recorder {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("done".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
#[tokio::test]
async fn parallel_projects_keep_their_own_instructions_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let model = Arc::new(Recorder::default());
    let app = open(&data, model.clone()).await;
    let mut sessions = Vec::new();
    for name in ["first", "second"] {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(
            path.join("AGENTS.md"),
            format!("private instructions for {name}"),
        )
        .unwrap();
        let project = app.create_project(path.clone(), None).await.unwrap();
        let id = SessionId::new();
        app.start_session(
            id,
            project.id,
            "test/model".into(),
            ItemId::new(),
            "hello".into(),
        )
        .await
        .unwrap();
        sessions.push((id, path, name));
    }
    for (id, _, _) in &sessions {
        app.drain(*id).await.unwrap();
    }
    app.shutdown().await.unwrap();
    let app = open(&data, model.clone()).await;
    for (id, path, name) in sessions {
        assert_eq!(app.workspace(id).await.unwrap().directory, path);
        let calls = model.0.lock().unwrap();
        let request = calls.iter().find(|r| r.session_id == Some(id)).unwrap();
        let records = request.context.effective_context();
        let files = records
            .iter()
            .filter_map(|r| match &r.update {
                ash_core::ContextUpdate::Instructions { files } => Some(files),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].body, format!("private instructions for {name}"));
    }
    app.shutdown().await.unwrap();
}
