use super::*;
use crate::flat_session_plan::{self, Plan};
use ash_core::{
    BranchId, InputMode, ItemBody, MessageContent, MessageSource, ProjectId, QueueOrder, Reference,
    SessionId, Submission, TurnId, TurnState,
};
use rusqlite::{params, Connection};
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
enum Defect {
    None,
    WrongInput,
    Followup,
    ChildReceiver,
    CallerSession,
    ExcludedCaller,
    ChannelTask,
    ReplyTo,
}

struct Fixture {
    source: Connection,
    plan: Plan,
    caller: SessionId,
    invocation: InvocationRef,
    input: ItemId,
}

fn fixture(defect: Defect) -> Fixture {
    let mut source = Connection::open_in_memory().unwrap();
    let project = ProjectId::new();
    let root = SessionId::new();
    let root_branch = BranchId::new();
    let caller = SessionId::new();
    let execution = TurnId::new();
    let tool = ItemId::new();
    let invocation = InvocationRef {
        session_id: caller,
        turn_id: execution,
        tool_item_id: tool,
    };
    let expected = ItemId::from(Uuid::new_v5(&Uuid::from(tool), b"ash.agent_input"));
    let input = if matches!(defect, Defect::WrongInput) {
        ItemId::new()
    } else {
        expected
    };
    let (receiver, branch, child_receiver) = if matches!(defect, Defect::ChildReceiver) {
        let child = SessionId::new();
        let child_branch = BranchId::new();
        (child, child_branch, Some((child, child_branch)))
    } else {
        (root, root_branch, None)
    };
    let mode = if matches!(defect, Defect::Followup) {
        InputMode::Followup
    } else {
        InputMode::Inject
    };
    let reply_to = matches!(defect, Defect::ReplyTo).then(|| Reference::Item {
        target: ItemRef {
            session_id: receiver,
            item_id: ItemId::new(),
            content_index: None,
        },
    });
    {
        let tx = source.transaction().unwrap();
        crate::initialize_schema(&tx).unwrap();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,'/fixture')",
            [project.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
             VALUES(?1,?2,?1,?3,'fixture','{\"model\":\"fixture/model\"}','1','1')",
            params![root.to_string(), project.to_string(), root_branch.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
            params![root_branch.to_string(), root.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            params![root.to_string(), project.to_string()],
        )
        .unwrap();
        if let Some((child, child_branch)) = child_receiver {
            tx.execute(
                "INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                 VALUES(?1,?2,?3,?3,?4,'child','{\"model\":\"fixture/model\"}','1','1')",
                params![
                    child.to_string(),
                    project.to_string(),
                    root.to_string(),
                    child_branch.to_string()
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
                params![child_branch.to_string(), child.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
                params![child.to_string(), project.to_string()],
            )
            .unwrap();
        }
        if matches!(defect, Defect::CallerSession) {
            let caller_branch = BranchId::new();
            tx.execute(
                "INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
                 VALUES(?1,?2,?1,?3,'caller','{\"model\":\"fixture/model\"}','1','1')",
                params![caller.to_string(), project.to_string(), caller_branch.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',2)",
                params![caller_branch.to_string(), caller.to_string()],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
                params![caller.to_string(), project.to_string()],
            )
            .unwrap();
        }
        let turn = TurnId::new();
        let state = TurnState::Pending { first_item: input };
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,'1',?4)",
            params![
                turn.to_string(),
                receiver.to_string(),
                branch.to_string(),
                serde_json::to_string(&state).unwrap()
            ],
        )
        .unwrap();
        let body = ItemBody::Message {
            source: MessageSource::Agent {
                source: Reference::Invocation {
                    target: invocation.clone(),
                },
            },
            content: vec![MessageContent::Text {
                text: "historical delivery".into(),
            }],
            submission: Some(Submission {
                original_branch_id: branch,
                original_mode: mode,
                queue_order: QueueOrder(1),
                created_at: "1".into(),
            }),
            reply_to,
        };
        tx.execute(
            "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
            params![
                input.to_string(),
                receiver.to_string(),
                turn.to_string(),
                serde_json::to_string(&body).unwrap()
            ],
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let mut plan = flat_session_plan::build_snapshot(&source).unwrap();
    if matches!(defect, Defect::ExcludedCaller) {
        plan.excluded_channel_sessions.insert(caller);
    }
    if matches!(defect, Defect::ChannelTask) {
        source.pragma_update(None, "foreign_keys", false).unwrap();
        source
            .execute(
                "INSERT INTO bot_tasks(task_input_id,channel_input_id) VALUES(?1,?2)",
                params![input.to_string(), ItemId::new().to_string()],
            )
            .unwrap();
    }
    Fixture {
        source,
        plan,
        caller,
        invocation,
        input,
    }
}

fn candidate() -> Connection {
    let mut target = Connection::open_in_memory().unwrap();
    let tx = target.transaction().unwrap();
    crate::initialize_flat_preview(&tx).unwrap();
    tx.commit().unwrap();
    target
}

#[test]
fn deleted_caller_invocation_reserves_only_the_original_session_identity() {
    let f = fixture(Defect::None);
    let absent: (bool, bool, bool) = f
        .source
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sessions WHERE id=?1),
                    NOT EXISTS(SELECT 1 FROM turns WHERE id=?2),
                    NOT EXISTS(SELECT 1 FROM items WHERE id=?3)",
            params![
                f.caller.to_string(),
                f.invocation.turn_id.to_string(),
                f.invocation.tool_item_id.to_string()
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(absent, (true, true, true));

    let mut target = candidate();
    let tx = target.transaction().unwrap();
    let changes = tx.total_changes();
    audit_invocation_inputs(&f.source, &tx, &f.plan).unwrap();

    assert_eq!(tx.total_changes(), changes + 1);
    let reserved: i64 = tx
        .query_row(
            "SELECT count(*) FROM session_tombstones WHERE session_id=?1",
            [f.caller.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reserved, 1);
    let fabricated: (i64, i64, i64, i64, i64) = tx
        .query_row(
            "SELECT (SELECT count(*) FROM sessions),
                    (SELECT count(*) FROM items),
                    (SELECT count(*) FROM flat_agent_creations),
                    (SELECT count(*) FROM imported_agent_creations),
                    (SELECT count(*) FROM imported_host_operations)",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(fabricated, (0, 0, 0, 0, 0));
    tx.commit().unwrap();
}

#[test]
fn deleted_caller_invocation_rejects_unverifiable_variants_without_reserving_an_id() {
    for defect in [
        Defect::WrongInput,
        Defect::Followup,
        Defect::ChildReceiver,
        Defect::CallerSession,
        Defect::ExcludedCaller,
        Defect::ChannelTask,
        Defect::ReplyTo,
    ] {
        let f = fixture(defect);
        let mut target = candidate();
        let tx = target.transaction().unwrap();
        let result = audit_invocation_inputs(&f.source, &tx, &f.plan);
        assert!(
            matches!(result, Err(Error::Invocation(id)) if id == f.input),
            "{defect:?}: {result:?}"
        );
        let reserved: i64 = tx
            .query_row("SELECT count(*) FROM session_tombstones", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(reserved, 0, "{defect:?}");
    }
}

#[test]
fn candidate_preserves_deleted_caller_invocation_and_reserves_only_its_session_id() {
    let f = fixture(Defect::None);
    let mut target = Connection::open_in_memory().unwrap();
    let report = crate::flat_candidate_import::build(&f.source, &mut target).unwrap();
    assert_eq!(
        (
            report.collaboration.operations,
            report.collaboration.creations
        ),
        (0, 0)
    );
    let (source, kind, caller, execution, tool): (String, String, String, String, String) = target
        .query_row(
            "SELECT json_extract(body,'$.source'),json_extract(body,'$.origin.kind'),
                    json_extract(body,'$.origin.target.session_id'),
                    json_extract(body,'$.origin.target.execution_id'),
                    json_extract(body,'$.origin.target.tool_item_id')
             FROM items WHERE id=?1",
            [f.input.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(source, "agent");
    assert_eq!(kind, "invocation");
    assert_eq!(caller, f.caller.to_string());
    assert_eq!(execution, f.invocation.turn_id.to_string());
    assert_eq!(tool, f.invocation.tool_item_id.to_string());
    let facts: (bool, bool, bool, i64, i64) = target
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1),
                    EXISTS(SELECT 1 FROM session_tombstones WHERE session_id=?1),
                    EXISTS(SELECT 1 FROM items WHERE id=?2),
                    (SELECT count(*) FROM flat_agent_creations),
                    (SELECT count(*) FROM imported_agent_creations)",
            params![f.caller.to_string(), f.invocation.tool_item_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(facts, (false, true, false, 0, 0));
    crate::verify_flat_preview(&target).unwrap();
}

#[test]
fn candidate_rolls_back_tampered_deleted_caller_invocations() {
    for defect in [
        Defect::WrongInput,
        Defect::Followup,
        Defect::ChildReceiver,
        Defect::CallerSession,
    ] {
        let f = fixture(defect);
        let mut target = Connection::open_in_memory().unwrap();
        let result = crate::flat_candidate_import::build(&f.source, &mut target);
        assert!(
            matches!(
                result,
                Err(crate::flat_candidate_import::Error::Collaboration(
                    Error::Invocation(id)
                )) if id == f.input
            ),
            "{defect:?}: {result:?}"
        );
        let objects: i64 = target
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(objects, 0, "{defect:?}");
    }
}
