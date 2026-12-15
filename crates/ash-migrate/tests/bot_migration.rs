//! Real schema24 Bot facts migrate through the explicit offline schema28 cutover.
#![cfg(unix)]
use ash_core::{BranchId, ItemId, ProjectId, SessionId, TurnId};
use rusqlite::{params, Connection};
use std::path::Path;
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
    assert!(ash_migrate::LockedDirectory::acquire(&data)
        .unwrap()
        .open_database()
        .is_err());
    migrate(&data, true).await;
    let lock = ash_migrate::LockedDirectory::acquire(&data).unwrap();
    let c = lock.open_database().unwrap();
    let project_id: String = c
        .query_row(
            "SELECT project_id FROM session_workspaces WHERE session_id=?1",
            [id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(project_id, project.to_string());
    let delivery: (String, String, String) = c
        .query_row(
            "SELECT state,reply_context,text FROM channel_deliveries WHERE input_id=?1",
            [input.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        delivery,
        (
            "sending".into(),
            "private-context".into(),
            "original reply".into()
        )
    );
    assert_eq!(
        std::fs::read_to_string(marker).unwrap(),
        "user-owned content"
    );
}
#[tokio::test]
async fn migration_preserves_the_frozen_bot_prompt() {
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
    let lock = ash_migrate::LockedDirectory::acquire(&data).unwrap();
    let c = lock.open_database().unwrap();
    let body: String = c
        .query_row(
            "SELECT json_extract(body,'$.system') FROM items WHERE id=?1 AND session_id=?2",
            params![baseline.to_string(), id.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(body, "responsive project coordinator");
}
