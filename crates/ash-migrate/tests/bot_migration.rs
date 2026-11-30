//! Real schema24 Bot facts migrate through the explicit offline schema28 cutover.
#![cfg(unix)]
use ash_app::{App, AppConfig, BotConfiguration, CreateBot, DeliveryState, Models};
use ash_core::{
    BranchId, InputMode, ItemBody, ItemId, MessageContent, MessageSource, ModelClient, ModelEvent,
    ModelRequest, ModelStream, ProjectId, ProtocolError, SessionId, StopReason, TurnId, TurnResult,
    TurnState,
};
use rusqlite::{params, Connection};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

#[derive(Default)]
struct Model(AtomicUsize);
impl ModelClient for Model {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
            StopReason::EndTurn,
        ))])))
    }
}
#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<ModelRequest>>);
impl ModelClient for Recording {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("confirmed".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
fn models(model: Arc<dyn ModelClient>) -> Arc<Models> {
    Arc::new(Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/model",model).unwrap())
}
fn frozen() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../scripts/fixtures/bot-profiles-schema25.json"
    ))
    .unwrap()
}

struct Fixture {
    db: Connection,
    id: SessionId,
    project: ProjectId,
    branch: BranchId,
}
impl Fixture {
    fn new(data: &Path, workspace: &Path, name: &str) -> Self {
        std::fs::create_dir_all(data).unwrap();
        std::fs::create_dir_all(workspace).unwrap();
        let db = Connection::open(data.join("ash.sqlite3")).unwrap();
        let messages = include_str!("../src/v27/storage/schema27/messages.sql")
            .split_once("CREATE TABLE agent_creations (")
            .unwrap()
            .0;
        db.execute_batch(&[include_str!("../../../scripts/fixtures/bots-source-schema24.sql"),messages,"CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT NOT NULL); PRAGMA user_version=24;"].concat()).unwrap();
        let id = SessionId::new();
        let project = ProjectId::new();
        let branch = BranchId::new();
        let profile = frozen()["legacy"].clone();
        let config =
            serde_json::json!({"model":"fixture/model","profile":profile,"system_prompt":null});
        let creation = serde_json::json!({"id":id,"project_id":project,"config":{"name":name,"profile":profile,"model":null,"enabled":false}});
        db.execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;")
            .unwrap();
        db.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            params![project.to_string(), workspace.to_string_lossy()],
        )
        .unwrap();
        db.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at) VALUES(?1,?2,?1,?3,?4,?5,'t','t')",params![id.to_string(),project.to_string(),branch.to_string(),name,config.to_string()]).unwrap();
        db.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
            params![branch.to_string(), id.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            params![id.to_string(), project.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,0,?2)",
            params![id.to_string(), creation.to_string()],
        )
        .unwrap();
        db.execute_batch("COMMIT; PRAGMA foreign_keys=ON;").unwrap();
        Self {
            db,
            id,
            project,
            branch,
        }
    }
    fn input(&self, id: ItemId, text: &str, origin: serde_json::Value) {
        self.db.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal',?4,1,'queued','t')",params![id.to_string(),self.id.to_string(),self.branch.to_string(),origin.to_string()]).unwrap();
        self.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",params![ash_core::PartId::new().to_string(),id.to_string(),serde_json::json!({"kind":"text","text":text}).to_string()]).unwrap();
    }
}
async fn migrate(data: &Path, require_policy_ack: bool) {
    let script = |v| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../scripts/migrate-schema{v}.py"))
    };
    if require_policy_ack {
        let rejected = tokio::process::Command::new("python3")
            .arg(script(25))
            .arg("--data-dir")
            .arg(data)
            .arg("--apply")
            .output()
            .await
            .unwrap();
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("accept-bot-policy-change"));
    }
    for version in [25, 26, 27] {
        let mut cmd = tokio::process::Command::new("python3");
        cmd.arg(script(version))
            .arg("--data-dir")
            .arg(data)
            .arg("--apply");
        if version == 25 {
            cmd.arg("--accept-bot-policy-change");
        }
        let output = cmd.output().await.unwrap();
        assert!(
            output.status.success(),
            "schema {version}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let db = Connection::open(data.join("ash.sqlite3")).unwrap();
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
                .unwrap(),
            version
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
    }
    let backup = data.join("schema27-backup.sqlite3");
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ash-migrate"))
        .arg("--data-dir")
        .arg(data)
        .arg("--apply")
        .arg("--backup")
        .arg(&backup)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let source = Connection::open(&backup).unwrap();
    assert_eq!(
        source
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        27
    );
    let target = Connection::open(data.join("ash.sqlite3")).unwrap();
    assert_eq!(
        target
            .pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        ash_migrate::CURRENT_SCHEMA_VERSION as u32
    );
    assert_eq!(
        target
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert!(!target
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query([])
        .unwrap()
        .next()
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn offline_bot_conversion_preserves_cwd_routes_model_intent_and_creation_replay_without_starting_work(
) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let workspace = directory.path().join("workspace");
    let fixture = Fixture::new(&data, &workspace, "Original Bot");
    let id = fixture.id;
    let project = fixture.project;
    let input = ItemId::new();
    fixture.input(
        input,
        "retained pending request",
        serde_json::json!({"kind":"channel","channel_id":"retained-route","sender":"sender"}),
    );
    let channel = serde_json::json!({
        "id": "retained-route",
        "name": "Fixture",
        "bot_id": id,
        "transport": {"kind": "local"},
        "conversation": "original-conversation",
        "allowed_senders": ["sender"],
        "enabled": true,
    });
    fixture
        .db
        .execute(
            "INSERT INTO channels(id,bot_id,config,enabled) VALUES(?1,?2,?3,1)",
            params!["retained-route", id.to_string(), channel.to_string()],
        )
        .unwrap();
    fixture.db.execute("INSERT INTO channel_inputs(input_id,channel_id,external_id,sender,conversation,reply_context) VALUES(?1,'retained-route','original-event','sender','original-conversation','private-context')",[input.to_string()]).unwrap();
    fixture.db.execute("INSERT INTO channel_deliveries(id,channel_id,input_id,external_id,conversation,reply_context,sequence,text,state,attempts,created_at,updated_at) VALUES('delivery','retained-route',?1,'original-event','original-conversation','private-context',1,'original reply','sending',1,'t','t')",[input.to_string()]).unwrap();
    drop(fixture);
    let marker = workspace.join("preserve.txt");
    std::fs::write(&marker, "user-owned content").unwrap();
    let model = Arc::new(Model::default());
    let models = models(model.clone());
    let open = || {
        App::open(
            AppConfig {
                data_dir: data.clone(),
                ..Default::default()
            },
            models.clone(),
        )
    };
    assert!(
        open().await.is_err(),
        "normal startup must refuse schema24 rather than migrate it"
    );
    migrate(&data, true).await;
    let c = Connection::open(data.join("ash.sqlite3")).unwrap();
    assert_eq!(
        c.query_row(
            "SELECT state FROM channel_deliveries WHERE id='delivery'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "sending"
    );
    drop(c);
    let app = open().await.unwrap();
    let request = CreateBot {
        id,
        config: BotConfiguration {
            name: "Original Bot".into(),
            model: None,
            profile: ash_app::BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            enabled: false,
        },
    };
    assert_eq!(app.workspace(id).await.unwrap().directory, workspace);
    assert_eq!(app.bot(id).await.unwrap().configuration, request.config);
    assert_eq!(
        app.create_bot(request).await.unwrap().session.session.id,
        id
    );
    assert!(
        app.channels().await.unwrap().is_empty(),
        "offline legacy routes are not connected"
    );
    let item = app.item(input).await.unwrap();
    assert_eq!(item.session_id, id);
    assert!(
        matches!(&item.body,ItemBody::Message {source:MessageSource::Channel {channel_id,sender},content,submission:Some(submission),..} if channel_id=="retained-route" && sender=="sender" && submission.original_mode==InputMode::Followup && matches!(content.as_slice(),[MessageContent::Text {text}] if text=="retained pending request"))
    );
    assert!(
        matches!(app.turn(item.turn_id).await.unwrap().state,TurnState::Pending {first_item} if first_item==input)
    );
    assert!(app.export_history(id).await.unwrap().is_empty());
    let deliveries = app.deliveries(Some(id)).await.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].state, DeliveryState::Unknown);
    assert_eq!(deliveries[0].input_id, input);
    assert_eq!(deliveries[0].attempts, 1);
    assert_eq!(
        deliveries[0].reply_context.as_deref(),
        Some("private-context")
    );
    assert_eq!(deliveries[0].conversation, "original-conversation");
    assert!(app.claim_delivery().await.unwrap().is_none());
    assert_eq!(
        std::fs::read_to_string(marker).unwrap(),
        "user-owned content"
    );
    assert_eq!(
        model.0.load(Ordering::SeqCst),
        0,
        "migration/reopen/query grant no model permission"
    );
    assert_eq!(
        app.bot(id).await.unwrap().session.session.project_id,
        project
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn migrated_bots_use_current_instructions_and_preserve_the_frozen_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let workspace = directory.path().join("workspace");
    let fixture = Fixture::new(&data, &workspace, "Legacy Bot");
    let id = fixture.id;
    let branch = fixture.branch;
    let input = ItemId::new();
    let turn = TurnId::new();
    let baseline = ItemId::new();
    let text = ItemId::new();
    fixture.input(
        input,
        "legacy confirmed work",
        serde_json::json!({"kind":"user"}),
    );
    fixture
        .db
        .execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;")
        .unwrap();
    fixture
        .db
        .execute(
            "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
            params![input.to_string(), turn.to_string()],
        )
        .unwrap();
    fixture.db.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','t','t')",params![turn.to_string(),id.to_string(),branch.to_string(),input.to_string()]).unwrap();
    fixture.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'context_baseline',?3)",params![baseline.to_string(),turn.to_string(),serde_json::json!({"kind":"context_baseline","values":[],"system":"responsive project coordinator"}).to_string()]).unwrap();
    fixture.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,1,'text',?3)",params![text.to_string(),turn.to_string(),serde_json::json!({"kind":"text","text":"confirmed"}).to_string()]).unwrap();
    fixture
        .db
        .execute(
            "UPDATE messages SET execution_kind='finished',finished_at='t',result=?2 WHERE id=?1",
            params![
                turn.to_string(),
                serde_json::json!({"kind":"stopped","detail":"EndTurn"}).to_string()
            ],
        )
        .unwrap();
    fixture
        .db
        .execute(
            "UPDATE branches SET head_message_id=?2 WHERE id=?1",
            params![branch.to_string(), turn.to_string()],
        )
        .unwrap();
    fixture.db.execute_batch("COMMIT;").unwrap();
    drop(fixture);
    migrate(&data, false).await;
    let model = Arc::new(Recording::default());
    let models = models(model.clone());
    let app = App::open(
        AppConfig {
            data_dir: data,
            ..Default::default()
        },
        models,
    )
    .await
    .unwrap();
    let history = app.export_history(id).await.unwrap();
    assert!(history.iter().flat_map(|(_,items)| items).any(|item| matches!(&item.body,ItemBody::ContextBaseline {system,..} if system.contains("responsive project coordinator"))));
    assert_eq!(
        model.0.lock().unwrap().len(),
        0,
        "reopen and reads must not start work"
    );
    for (turn, items) in &history {
        assert_eq!(app.turn(turn.id).await.unwrap(), *turn);
        for item in items {
            assert_eq!(*app.item(item.id).await.unwrap(), *item);
        }
    }
    app.set_bot_enabled(id, true).await.unwrap();
    app.followup(branch, ItemId::new(), "new coordination task".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(id).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    {
        let requests = model.0.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "explicit new input must reach the model after migration"
        );
        assert!(requests[0]
            .system
            .as_deref()
            .unwrap()
            .contains("Delegate bounded file"));
    }
    for (turn, items) in history {
        assert_eq!(app.turn(turn.id).await.unwrap(), turn);
        for item in items {
            assert_eq!(
                *app.item(item.id).await.unwrap(),
                item,
                "old items and frozen system must not be rewritten"
            );
        }
    }
    app.shutdown().await.unwrap();
}
