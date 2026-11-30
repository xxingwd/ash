//! Exercise current Goal operations after a historical database conversion.
use ash_agent::AgentConfig;
use ash_app::{App, AppConfig, GoalAction, GoalRecord, Models};
use ash_core::{
    BranchId, ItemBody, ItemId, ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Model {
    requests: Mutex<Vec<ModelRequest>>,
    steps: Mutex<HashMap<SessionId, VecDeque<Vec<ModelEvent>>>>,
    holds: Mutex<HashMap<SessionId, Arc<Notify>>>,
    started: Notify,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let session = request.session_id.unwrap();
        let events = self
            .steps
            .lock()
            .unwrap()
            .get_mut(&session)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| vec![ModelEvent::Text("confirmed fact".into())]);
        let hold = self.holds.lock().unwrap().remove(&session);
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(hold) = hold {
                    hold.notified().await;
                }
                futures::stream::iter(
                    events
                        .into_iter()
                        .chain([ModelEvent::Stop(StopReason::EndTurn)])
                        .map(Ok),
                )
            })
            .flatten(),
        ))
    }
}
impl Model {
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}
async fn open(data: &Path, model: Arc<Model>) -> App {
    let models = Models::from_config(serde_json::from_value(json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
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
async fn set(app: &App, session: SessionId, revision: u64, action: GoalAction) -> GoalRecord {
    app.update_goal(session, revision, action).await.unwrap()
}
fn create(content: &str) -> GoalAction {
    GoalAction::Create {
        content: content.into(),
    }
}
#[tokio::test]
async fn migrated_schema_twenty_five_preserves_real_history_and_supports_goal_transactions() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(Model::default());
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("ash.lock"), "").unwrap();
    let session = SessionId::new();
    let project = ash_core::ProjectId::new();
    let branch = BranchId::new();
    let input = ItemId::new();
    let execution = ash_core::TurnId::new();
    let part = ItemId::new();
    let agent_config = AgentConfig::new(ModelId::new("fixture/model"), None, None);
    let expected_session = ash_app::Session {
        id: session,
        project_id: project,
        parent_id: None,
        root_id: session,
        selected_branch_id: branch,
        name: "fixture".into(),
        title: None,
        config: agent_config.clone(),
        archived: false,
        revision: 0,
        origin: None,
        created_at: "t".into(),
        updated_at: "t".into(),
    };
    {
        let c = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
        c.execute_batch(&[include_str!("../src/v27/storage/schema27/base.sql"),include_str!("../src/v27/storage/schema27/messages.sql"),include_str!("../src/v27/storage/schema27/bots.sql"),include_str!("../src/v27/storage/schema27/operations.sql"),include_str!("../src/v27/storage/schema27/workspaces.sql"),"PRAGMA user_version=25; COMMIT; PRAGMA foreign_keys=ON; BEGIN; PRAGMA defer_foreign_keys=ON;"].concat()).unwrap();
        c.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            rusqlite::params![project.to_string(), directory.path().to_string_lossy()],
        )
        .unwrap();
        c.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,'fixture',?4,'t','t')",rusqlite::params![session.to_string(),project.to_string(),branch.to_string(),serde_json::to_string(&agent_config).unwrap()]).unwrap();
        c.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
            rusqlite::params![branch.to_string(), session.to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            rusqlite::params![session.to_string(), project.to_string()],
        )
        .unwrap();
        c.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal','{\"kind\":\"user\"}',1,'queued','t')",rusqlite::params![input.to_string(),session.to_string(),branch.to_string()]).unwrap();
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![ash_core::PartId::new().to_string(),input.to_string(),json!({"kind":"text","text":"historical request"}).to_string()]).unwrap();
        c.execute(
            "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
            rusqlite::params![input.to_string(), execution.to_string()],
        )
        .unwrap();
        c.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','t','t')",rusqlite::params![execution.to_string(),session.to_string(),branch.to_string(),input.to_string()]).unwrap();
        c.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![part.to_string(),execution.to_string(),json!({"kind":"text","text":"confirmed fact"}).to_string()]).unwrap();
        c.execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result=?2 WHERE id=?1",
            rusqlite::params![
                execution.to_string(),
                json!({"kind":"stopped","detail":"EndTurn"}).to_string()
            ],
        )
        .unwrap();
        c.execute(
            "UPDATE branches SET head_message_id=?2 WHERE id=?1",
            rusqlite::params![branch.to_string(), execution.to_string()],
        )
        .unwrap();
        c.execute_batch("COMMIT;").unwrap();
    }
    let config = AppConfig {
        data_dir: data.clone(),
        ..Default::default()
    };
    let error = match App::open(config, Arc::new(Models::from_config(serde_json::from_value(json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    })).unwrap()).unwrap())).await {
        Ok(_) => panic!("schema 25 was accepted without migration"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("unsupported database schema 25"), "{error}");
    for version in [26, 27] {
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("python3")
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join(format!("../../scripts/migrate-schema{version}.py")),
                )
                .arg("--data-dir")
                .arg(&data)
                .arg("--apply")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let backup = directory.path().join("schema27-backup.sqlite3");
    let migrated = tokio::process::Command::new(env!("CARGO_BIN_EXE_ash-migrate"))
        .arg("--data-dir")
        .arg(&data)
        .arg("--apply")
        .arg("--backup")
        .arg(&backup)
        .output()
        .await
        .unwrap();
    assert!(
        migrated.status.success(),
        "{}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    let db = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        ash_migrate::CURRENT_SCHEMA_VERSION as u32
    );
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query([])
        .unwrap()
        .next()
        .unwrap()
        .is_some());
    drop(db);
    let app = open(&data, model.clone()).await;
    assert_eq!(
        app.session(session).await.unwrap().session,
        expected_session
    );
    let history = app.export_history(session).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].0.id, execution);
    assert_eq!(history[0].1.len(), 2);
    assert_eq!(history[0].1[0].id, input);
    assert!(
        matches!(&history[0].1[0].body,ItemBody::Message {source:ash_core::MessageSource::User,content,..} if matches!(content.as_slice(),[ash_core::MessageContent::Text {text}] if text=="historical request"))
    );
    assert_eq!(history[0].1[1].id, part);
    assert!(
        matches!(&history[0].1[1].body,ItemBody::Message {source:ash_core::MessageSource::Assistant,content,..} if matches!(content.as_slice(),[ash_core::MessageContent::Text {text}] if text=="confirmed fact"))
    );

    assert_eq!(app.goal(session).await.unwrap().revision, 0);
    let created = set(&app, session, 0, create("post-migration task")).await;
    assert_eq!(app.goal(session).await.unwrap(), created);
    let cleared = set(&app, session, 1, GoalAction::Clear {}).await;
    assert_eq!(cleared.revision, 2);
    assert!(cleared.goal.is_none());
    assert_eq!(app.export_history(session).await.unwrap(), history);
    assert_eq!(
        model.calls(),
        0,
        "migration and Goal transactions never authorize work"
    );
    app.shutdown().await.unwrap();
}
