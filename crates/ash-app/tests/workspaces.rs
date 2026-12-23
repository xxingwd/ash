use ash_app::{App, AppConfig, Models};
use ash_core::{
    ContextUpdate, InputMode, ItemId, ModelClient, ModelEvent, ModelItem, ModelRequest,
    ModelStream, ProtocolError, SessionId, StopReason,
};
use std::sync::{Arc, Mutex};

async fn open(data: &std::path::Path, model: Arc<dyn ModelClient>) -> App {
    let models = Models::from_config(
        serde_json::from_value(serde_json::json!({
            "providers": {"test": {"models": {
                "model": {"protocol": "openai", "context_window": 200000}
            }}}
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("test/model", model)
    .unwrap();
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
    for name in ["first", "second", "initially-missing"] {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        if name != "initially-missing" {
            std::fs::write(
                path.join("AGENTS.md"),
                format!("private instructions for {name}"),
            )
            .unwrap();
        }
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
        let initial = format!("private instructions for {name}");
        let added = name == "initially-missing";
        if added {
            std::fs::write(path.join("AGENTS.md"), &initial).unwrap();
        }
        let branch = app
            .read_session(id)
            .await
            .unwrap()
            .session
            .selected_branch_id;
        app.send(
            branch,
            ItemId::new(),
            "continue".into(),
            InputMode::Followup,
        )
        .await
        .unwrap();
        app.drain(id).await.unwrap();
        let calls = model.0.lock().unwrap();
        let requests = calls
            .iter()
            .filter(|r| r.session_id == Some(id))
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 2);
        let system = requests[0].system.as_deref().unwrap();
        assert_eq!(system.contains(&initial), !added);
        assert_eq!(requests[1].system.as_deref(), Some(system));
        assert!(requests[0].context.current().unwrap().1.is_empty());
        let updates = requests[1]
            .context
            .current()
            .unwrap()
            .1
            .iter()
            .filter_map(|item| match item.as_ref() {
                ModelItem::Context(record)
                    if matches!(record.update, ContextUpdate::Instructions { .. }) =>
                {
                    Some(record)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), usize::from(added));
        let records = requests[1].context.effective_context();
        assert!(records.iter().any(|record| matches!(&record.update,
            ContextUpdate::Instructions { files } if matches!(files.as_slice(), [file] if file.body == initial)
        )));
    }
    app.shutdown().await.unwrap();
}
