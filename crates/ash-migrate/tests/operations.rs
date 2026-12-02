use ash_app::{AgentProfile, App, AppConfig, CreateAgent, Models, OperationId};
use ash_core::{
    ItemBody, ItemId, MessageContent, ModelClient, ModelEvent, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason,
};
use serde_json::json;
use std::{path::Path, sync::Arc};

struct Gate;
impl ModelClient for Gate {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("finished".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
fn models(gate: Arc<Gate>) -> Arc<Models> {
    Arc::new(Models::from_config(serde_json::from_value(json!({"providers":{"p":{"api_key":"test","models":{
        "m":{"protocol":"openai","context_window":200000}, "other":{"protocol":"openai","context_window":200000}
    }}}})).unwrap()).unwrap().with_client("p/m", gate.clone()).unwrap().with_client("p/other", gate).unwrap())
}
fn config(path: &Path) -> AppConfig {
    AppConfig {
        data_dir: path.into(),
        ..Default::default()
    }
}
fn create(text: &str) -> CreateAgent {
    CreateAgent {
        name: "reviewer".into(),
        input: text.into(),
        profile: Some(AgentProfile::Review),
        request_id: None,
    }
}
fn item_text(item: &ash_core::Item) -> String {
    match &item.body {
        ItemBody::Message { content, .. } => content
            .iter()
            .filter_map(|part| match part {
                MessageContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect(),
        _ => panic!("expected message item"),
    }
}

fn db(path: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path.join("ash.sqlite3")).unwrap()
}

#[tokio::test]
async fn offline_schema_twenty_two_migrates_in_order_before_the_real_host_reopens() {
    let original = tempfile::tempdir().unwrap();
    let gate = Arc::new(Gate);
    let app = App::open(config(original.path()), models(gate.clone()))
        .await
        .unwrap();
    let project = app
        .create_project(original.path().into(), None)
        .await
        .unwrap();
    let owner = SessionId::new();
    app.create_session(owner, project.id, None, None)
        .await
        .unwrap();
    let source = ItemId::new();
    let session = app.session(owner).await.unwrap().session;
    let project = app
        .projects()
        .await
        .unwrap()
        .into_iter()
        .find(|project| project.id == session.project_id)
        .unwrap();
    app.shutdown().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ash.lock"), "").unwrap();
    let c = db(dir.path());
    let app_schema = include_str!("../../../scripts/fixtures/app-schema18.sql").replace(
        "CHECK(archived IN(0,1)));",
        "CHECK(archived IN(0,1)),sort_order INTEGER NOT NULL DEFAULT 0);",
    );
    c.execute_batch(&format!(
        "{}{}{} ALTER TABLE bots ADD COLUMN model_override TEXT; PRAGMA user_version=22;",
        app_schema,
        include_str!("../../../scripts/fixtures/messages-schema22.sql"),
        include_str!("../../../scripts/fixtures/bots-schema21.sql"),
    ))
    .unwrap();
    c.execute_batch("BEGIN").unwrap();
    c.execute(
        "INSERT INTO projects(id,directory,sort_order) VALUES(?1,?2,0)",
        rusqlite::params![project.id.to_string(), project.directory.to_string_lossy()],
    )
    .unwrap();
    c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,?4,?5,?6,?7)",
        rusqlite::params![owner.to_string(), project.id.to_string(), session.selected_branch_id.to_string(), session.name, serde_json::to_string(&session.config).unwrap(), session.created_at, session.updated_at]).unwrap();
    c.execute(
        "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'{}',2)",
        rusqlite::params![session.selected_branch_id.to_string(), owner.to_string()],
    )
    .unwrap();
    c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,queue_order,input_origin,input_mode,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal',1,'{\"kind\":\"user\"}','followup','queued',?4)",
        rusqlite::params![source.to_string(), owner.to_string(), session.selected_branch_id.to_string(), session.created_at]).unwrap();
    c.execute(
        "INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",
        rusqlite::params![
            uuid::Uuid::new_v4().to_string(),
            source.to_string(),
            json!({"kind":"text","text":"original request"}).to_string()
        ],
    )
    .unwrap();
    c.execute_batch("COMMIT").unwrap();
    drop(c);
    assert!(App::open(config(dir.path()), models(gate.clone()))
        .await
        .is_err());
    for version in 23..=27 {
        let path = dir.path().to_path_buf();
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new("python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("../../scripts/migrate-schema{version}.py")),
                )
                .arg("--data-dir")
                .arg(path)
                .arg("--apply")
                .output()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            db(dir.path())
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            version
        );
    }
    let database = dir.path().join("ash.sqlite3");
    let before = std::fs::read(&database).unwrap();
    assert!(App::open(config(dir.path()), models(gate.clone()))
        .await
        .is_err());
    assert_eq!(std::fs::read(&database).unwrap(), before);
    let migration_dir = dir.path().to_owned();
    let backup = original.path().join("schema-27.sqlite3");
    let backup_path = backup.clone();
    tokio::task::spawn_blocking(move || ash_migrate::apply(&migration_dir, &backup_path))
        .await
        .unwrap()
        .unwrap();
    let backup = rusqlite::Connection::open(backup).unwrap();
    assert_eq!(
        backup
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        27
    );
    assert_eq!(
        db(dir.path())
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        ash_migrate::CURRENT_SCHEMA_VERSION
    );
    let app = App::open(config(dir.path()), models(gate)).await.unwrap();
    assert_eq!(
        app.workspace(owner).await.unwrap().id,
        app.session(owner).await.unwrap().session.project_id
    );
    assert_eq!(
        item_text(&app.item(source).await.unwrap()),
        "original request"
    );
    let host = app.collaboration(owner, source).await.unwrap();
    let operation = OperationId::new();
    let receipt = host
        .create(operation, create("post-migration child"))
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    assert_eq!(
        host.create(operation, create("post-migration child"))
            .await
            .unwrap(),
        receipt
    );
    app.shutdown().await.unwrap();
}
