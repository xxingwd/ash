//! Test-only writer for explicit schema27 facts; never used by the online Store.
use ash_core::{BranchId, ProjectId, SessionId};
use rusqlite::{params, Connection};
use std::path::Path;

pub(super) struct SourceFixture {
    pub db: Connection,
    pub project: ProjectId,
    pub root: SessionId,
    pub branch: BranchId,
}

impl SourceFixture {
    pub fn new(directory: &Path) -> Self {
        std::fs::write(directory.join("ash.lock"), "").unwrap();
        let db = Connection::open(directory.join("ash.sqlite3")).unwrap();
        db.execute_batch(
            &[
                include_str!("storage/schema27/base.sql"),
                include_str!("storage/schema27/messages.sql"),
                include_str!("storage/schema27/bots.sql"),
                include_str!("storage/schema27/operations.sql"),
                include_str!("storage/schema27/workspaces.sql"),
                include_str!("storage/schema27/goals.sql"),
                "PRAGMA user_version=27; COMMIT; PRAGMA foreign_keys=ON;",
            ]
            .concat(),
        )
        .unwrap();
        let project = ProjectId::new();
        let root = SessionId::new();
        let branch = BranchId::new();
        db.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,?2)",
            params![project.to_string(), directory.to_string_lossy()],
        )
        .unwrap();
        let fixture = Self {
            db,
            project,
            root,
            branch,
        };
        fixture.session(root, None, root, branch, None);
        fixture
    }

    pub fn session(
        &self,
        id: SessionId,
        parent: Option<SessionId>,
        root: SessionId,
        branch: BranchId,
        origin: Option<&str>,
    ) {
        self.session_in_project(id, parent, root, branch, origin, self.project);
    }

    pub fn session_in_project(
        &self,
        id: SessionId,
        parent: Option<SessionId>,
        root: SessionId,
        branch: BranchId,
        origin: Option<&str>,
        project: ProjectId,
    ) {
        let config = serde_json::to_string(&ash_agent::AgentConfig::new(
            ash_core::ModelId::new("fixture/model"),
            None,
            None,
        ))
        .unwrap();
        self.db
            .execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;")
            .unwrap();
        self.db.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,origin,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,'fixture',?6,?7,'2026-01-01','2026-01-01')", params![id.to_string(), project.to_string(), parent.map(|x|x.to_string()), root.to_string(), branch.to_string(), config, origin]).unwrap();
        self.db
            .execute(
                "INSERT INTO branches(id,session_id,request) VALUES(?1,?2,'null')",
                params![branch.to_string(), id.to_string()],
            )
            .unwrap();
        self.db
            .execute(
                "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
                params![id.to_string(), project.to_string()],
            )
            .unwrap();
        self.db.execute_batch("COMMIT;").unwrap();
    }
}

impl SourceFixture {
    pub fn queued(
        &self,
        session: SessionId,
        branch: BranchId,
        id: ash_core::MessageId,
        order: u64,
        text: &str,
        origin: crate::legacy::InputOrigin,
    ) {
        let order = i64::try_from(order).unwrap();
        let origin = serde_json::to_string(&origin).unwrap();
        let payload = serde_json::json!({"kind":"text","text":text}).to_string();
        self.db.execute("INSERT INTO messages(id,session_id,branch_id,role,kind,input_origin,queue_order,delivery_kind,created_at) VALUES(?1,?2,?3,'user','normal',?4,?5,'queued','2026-01-01')", params![id.to_string(),session.to_string(),branch.to_string(),origin,order]).unwrap();
        self.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",params![ash_core::PartId::new().to_string(),id.to_string(),payload]).unwrap();
        self.db
            .execute(
                "UPDATE branches SET next_queue=?2 WHERE id=?1",
                params![branch.to_string(), order + 1],
            )
            .unwrap();
    }
    pub fn start(
        &self,
        session: SessionId,
        branch: BranchId,
        input: ash_core::MessageId,
        execution: ash_core::MessageId,
    ) {
        self.db
            .execute_batch("BEGIN; PRAGMA defer_foreign_keys=ON;")
            .unwrap();
        self.db
            .execute(
                "UPDATE messages SET depth=0,delivery_kind='claimed',delivery_by=?2 WHERE id=?1",
                params![input.to_string(), execution.to_string()],
            )
            .unwrap();
        self.db.execute("INSERT INTO messages(id,session_id,branch_id,parent_id,depth,role,kind,execution_kind,started_at,created_at) VALUES(?1,?2,?3,?4,1,'assistant','normal','running','2026-01-01','2026-01-01')",params![execution.to_string(),session.to_string(),branch.to_string(),input.to_string()]).unwrap();
        self.db
            .execute(
                "UPDATE branches SET head_message_id=?2 WHERE id=?1",
                params![branch.to_string(), execution.to_string()],
            )
            .unwrap();
        self.db.execute_batch("COMMIT;").unwrap();
    }
    pub fn tool(
        &self,
        execution: ash_core::MessageId,
        part: ash_core::PartId,
        name: &str,
        input: &serde_json::Value,
        output: &str,
    ) {
        let payload = serde_json::json!({"kind":"tool", "call_id":ash_core::ToolCallId::new(), "name":name, "progress":{"kind":"finished", "preview":ash_core::ToolPreview::default(), "result":{"success":true}}});
        let result: Result<ash_core::ToolOutput, String> = Ok(output.into());
        self.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload,input_payload,result_payload) VALUES(?1,?2,0,'tool',?3,?4,?5)", params![part.to_string(),execution.to_string(),payload.to_string(),input.to_string(),serde_json::to_string(&crate::tool_result::metadata(&result)).unwrap()]).unwrap();
    }
    pub fn finish(&self, execution: ash_core::MessageId) {
        let result = crate::legacy::MessageResult::Stopped(ash_core::StopReason::EndTurn);
        self.db.execute("UPDATE messages SET execution_kind='finished',finished_at='2026-01-02',result=?2,input_tokens=13,output_tokens=2,generation_ms=3 WHERE id=?1",params![execution.to_string(),serde_json::to_string(&result).unwrap()]).unwrap();
    }
}
