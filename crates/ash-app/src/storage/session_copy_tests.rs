use super::*;
use ash_core::{InputMode, ProjectId, QueueOrder, Submission, Usage};
use rusqlite::Connection;
use serde_json::json;

const AT: &str = "2026-01-01T00:00:00Z";

struct Fixture {
    db: Connection,
    source: SessionId,
    writer: BranchId,
    selected: BranchId,
    inherited: Uuid,
    detached: Uuid,
    suffix: Uuid,
    image: ItemId,
    summary: ItemId,
    pending: ItemId,
    withdrawn: ItemId,
    historical_execution: Uuid,
}

fn input(
    tx: &Transaction<'_>,
    source: SessionId,
    branch: BranchId,
    item: ItemId,
    queue_order: u64,
    image: bool,
) {
    let submission = Submission {
        original_branch_id: branch,
        original_mode: InputMode::Followup,
        queue_order: QueueOrder(queue_order),
        created_at: AT.into(),
    };
    let body = if image {
        json!({"kind":"image", "media_type":"image/png"})
    } else {
        json!({"kind":"text", "text":"input"})
    };
    let preview = if image {
        json!({"kind":"image", "media_type":"image/png", "content_index":0})
    } else {
        json!({"kind":"text", "text":"input", "truncated":false})
    };
    tx.execute(
        "INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview)
        VALUES (?1,?2,?3,'message','public',?4,?5)",
        params![
            item.to_string(),
            source.to_string(),
            branch.to_string(),
            json!({"source":"user","content":[body],"submission":submission}).to_string(),
            json!({"source":"user","content":[preview],"submission":submission}).to_string()
        ],
    )
    .unwrap();
}

impl Fixture {
    fn new() -> Self {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        crate::storage::database::initialize(&db).unwrap();
        let project = ProjectId::from(Uuid::from_u128(1));
        let source = SessionId::from(Uuid::from_u128(2));
        let writer = BranchId::from(Uuid::from_u128(3));
        let selected = BranchId::from(Uuid::from_u128(4));
        let inherited = Uuid::from_u128(5);
        let detached = Uuid::from_u128(6);
        let suffix = Uuid::from_u128(7);
        let image = ItemId::from(Uuid::from_u128(8));
        let summary = ItemId::from(Uuid::from_u128(9));
        let pending = ItemId::from(Uuid::from_u128(10));
        let withdrawn = ItemId::from(Uuid::from_u128(11));
        let historical_execution = Uuid::from_u128(12);
        let tx = db.transaction().unwrap();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
            [project.to_string()],
        )
        .unwrap();
        let config = encode(&ash_agent::AgentConfig::new(
            ash_core::ModelId::new("fixture/model"),
            None,
            None,
        ))
        .unwrap();
        tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage,dispatch_state,last_result)
            VALUES (?1,?2,?1,?3,'original',?4,?5,?5,?6,'resume','done')", params![source.to_string(), project.to_string(), selected.to_string(),config,AT,encode(&Usage::default()).unwrap()]).unwrap();
        let source_key = source.to_string();
        tx.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES (?1,?2)",
            params![source_key, project.to_string()],
        )
        .unwrap();
        for branch in [writer, selected] {
            tx.execute("INSERT INTO branches(id,session_id,next_position,next_queue,queue_version,provider_floor,resume_through)
                VALUES (?1,?2,12,4,5,1,3)", params![branch.to_string(), source_key]).unwrap();
        }
        input(&tx, source, writer, image, 1, true);
        let bytes = vec![1u8, 43, 87, 0];
        tx.execute(
            "INSERT INTO item_images VALUES (?1,0,?2)",
            params![image.to_string(), bytes],
        )
        .unwrap();
        tx.execute(
            "UPDATE items SET position=1,provider='secret' WHERE id=?1",
            [image.to_string()],
        )
        .unwrap();
        input(&tx, source, selected, pending, 2, false);
        input(&tx, source, selected, withdrawn, 3, false);
        let hidden_pending = ItemId::from(Uuid::from_u128(13));
        input(&tx, source, writer, hidden_pending, 2, false);
        for (branch, item) in [(selected, pending), (writer, hidden_pending)] {
            tx.execute(
                "INSERT INTO queue VALUES (?1,?2,2,?3,'followup',?4)",
                params![
                    source_key,
                    branch.to_string(),
                    item.to_string(),
                    historical_execution.to_string()
                ],
            )
            .unwrap();
        }
        tx.execute(
            "INSERT INTO branch_marks(branch_id,position,kind,execution_id,result) VALUES (?1,3,'closed',?2,'done')",
            params![writer.to_string(), historical_execution.to_string()],
        )
        .unwrap();
        let assistant = ItemId::from(Uuid::from_u128(14));
        tx.execute("INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,provider) VALUES (?1,?2,?3,10,'message','public',?4,?5,NULL)", params![assistant.to_string(), source_key, writer.to_string(), json!({"source":"assistant","text":"detached","incomplete":false}).to_string(),json!({"source":"assistant","text":"detached","incomplete":false,"truncated":false}).to_string()]).unwrap();
        tx.execute(
            "INSERT INTO history_spans VALUES (?1,?2,?3,1,3,NULL,NULL)",
            params![inherited.to_string(), source_key, writer.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO history_spans VALUES (?1,?2,?3,10,10,NULL,NULL)",
            params![detached.to_string(), source_key, writer.to_string()],
        )
        .unwrap();
        let coverage = Cut {
            span: inherited,
            position: super::super::Position::new(3).unwrap(),
        };
        tx.execute(
            "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,provider) VALUES (?1,?2,?3,4,'summary','public',?4,'{}',NULL)",
            params![
                summary.to_string(),
                source_key,
                selected.to_string(),
                encode(&compaction::Body::Finished {
                    text: "summary".into(),
                    covered: coverage,
                    through: super::super::Position::new(1).unwrap(),
                    values: vec![],
                    system: String::new(),
                })
                .unwrap()
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO history_spans VALUES (?1,?2,?3,4,4,?4,3)",
            params![
                suffix.to_string(),
                source_key,
                selected.to_string(),
                inherited.to_string()
            ],
        )
        .unwrap();
        for (branch, span, position) in [(selected, suffix, 4), (writer, detached, 10)] {
            tx.execute(
                "UPDATE branches SET head_span_id=?2,head_position=?3,history_head=?3 WHERE id=?1",
                params![branch.to_string(), span.to_string(), position],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        Self {
            db,
            source,
            writer,
            selected,
            inherited,
            detached,
            suffix,
            image,
            summary,
            pending,
            withdrawn,
            historical_execution,
        }
    }

    fn copy(&mut self, destination: SessionId) -> Result<Option<BranchScope>> {
        let tx = self.db.transaction().map_err(db)?;
        let scope = copy_in(
            &tx,
            &get_session(&tx, self.source)?,
            destination,
            None,
            || Ok(()),
        )?;
        tx.commit().map_err(db)?;
        Ok(scope)
    }
}

#[test]
fn session_copy_preserves_independent_fixed_paths_and_paused_submissions() {
    let mut f = Fixture::new();
    let destination = SessionId::from(Uuid::from_u128(100));
    let result = f.copy(destination).unwrap().unwrap();
    assert_eq!(f.copy(destination).unwrap(), None);
    let selected = copy_id(destination, "branch", Uuid::from(f.selected)).to_string();
    let writer = copy_id(destination, "branch", Uuid::from(f.writer)).to_string();
    assert_eq!(result.branch_id.to_string(), selected);
    let db = &f.db;
    let dest = destination.to_string();
    let inherited = copy_id(destination, "span", f.inherited).to_string();
    let detached = copy_id(destination, "span", f.detached).to_string();
    let suffix = copy_id(destination, "span", f.suffix).to_string();
    let head = |branch| {
        db.query_row("SELECT head_span_id,head_position,next_position,resume_through,provider_floor FROM branches WHERE id=?1", [branch], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,Option<i64>>(4)?))).unwrap()
    };
    assert_eq!(head(&selected), (suffix.clone(), 4, 12, 0, Some(1)));
    assert_eq!(head(&writer), (detached, 10, 12, 0, Some(1)));
    let (parent, cut): (String, i64) = db
        .query_row(
            "SELECT parent_span_id,parent_position FROM history_spans WHERE id=?1",
            [&suffix],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((parent, cut), (inherited.clone(), 3));

    let copied_image = copy_id(destination, "item", Uuid::from(f.image)).to_string();
    let (blob,index,provider): (Vec<u8>,i64,Option<String>) = db.query_row("SELECT data,content_index,i.provider FROM item_images JOIN items i ON i.id=item_id WHERE item_id=?1", [copied_image], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!((blob, index, provider), (vec![1, 43, 87, 0], 0, None));
    let covered: String = db
        .query_row(
            "SELECT json_extract(body,'$.covered.span') FROM items WHERE id=?1",
            [copy_id(destination, "item", Uuid::from(f.summary)).to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(covered, inherited);
    let closed: String = db
        .query_row(
            "SELECT execution_id FROM branch_marks WHERE branch_id=?1 AND kind='closed'",
            [&writer],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        closed,
        copy_id(destination, "execution", f.historical_execution).to_string()
    );
    let (dispatch,promoted,queue_grants): (String,i64,i64) = db.query_row("SELECT dispatch_state,(SELECT count(*) FROM queue WHERE session_id=s.id AND promoted_for IS NOT NULL),(execution_id IS NOT NULL OR consumed_through IS NOT NULL) FROM sessions s WHERE id=?1", [&dest], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(
        (dispatch.as_str(), promoted, queue_grants),
        ("paused", 0, 0)
    );
    let (queued, mode): (String, String) = db
        .query_row(
            "SELECT item_id,mode FROM queue WHERE session_id=?1 AND branch_id=?2 AND queue_order=2",
            params![dest, selected],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (queued, mode),
        (
            copy_id(destination, "item", Uuid::from(f.pending)).to_string(),
            "followup".into()
        )
    );
    let (withdrawn,submission,position): (bool,String,Option<i64>) = db.query_row("SELECT NOT EXISTS(SELECT 1 FROM queue WHERE item_id=i.id),json_extract(body,'$.submission.original_branch_id'),position FROM items i WHERE id=?1", [copy_id(destination,"item",Uuid::from(f.withdrawn)).to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!((withdrawn, submission, position), (true, selected, None));
    let items: i64 = db
        .query_row(
            "SELECT count(*) FROM items WHERE session_id=?1",
            [dest],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(items, 6);
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn session_copy_rejects_running_and_rolls_back_later_trigger_failure() {
    let mut f = Fixture::new();
    let destination = SessionId::from(Uuid::from_u128(101));
    f.db.execute("UPDATE sessions SET execution_id=?2,execution_branch_id=selected_branch_id,started_at=?3 WHERE id=?1", params![f.source.to_string(),Uuid::from_u128(102).to_string(),AT]).unwrap();
    assert!(matches!(
        f.copy(destination),
        Err(AshError::App(AppError::Busy))
    ));
    f.db.execute(
        "UPDATE sessions SET execution_id=NULL,execution_branch_id=NULL,started_at=NULL",
        [],
    )
    .unwrap();
    f.db.execute_batch("CREATE TEMP TRIGGER copy_fault BEFORE INSERT ON history_spans BEGIN SELECT RAISE(ABORT,'copy fixture fault'); END;").unwrap();
    assert!(f.copy(destination).is_err());
    let (sessions,items,blobs): (i64,i64,i64) = f.db.query_row("SELECT (SELECT count(*) FROM sessions),(SELECT count(*) FROM items),(SELECT count(*) FROM item_images)", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!((sessions, items, blobs), (1, 6, 1));
    f.db.execute_batch("DROP TRIGGER copy_fault").unwrap();
    assert!(f.copy(destination).unwrap().is_some());
}

#[test]
fn session_copy_remaps_provider_call_strings_and_keeps_recovered_reservations_private() {
    let mut f = Fixture::new();
    let destination = SessionId::from(Uuid::from_u128(110));
    let tool = ItemId::from(Uuid::from_u128(111));
    let reservation = ItemId::from(Uuid::from_u128(112));
    let receipt = json!({"kind":"edit","path":"/trusted/file"}).to_string();
    let call = "call_1/任意文本";
    let body = json!({"call_id":call,"name":"calculator","member":{"background":false,"index":0,"count":1,"parent_tool_id":null},"detail":{"input":{"call_id":call}, "result":{"kind":"output","text":"2"}}}).to_string();
    let preview =
        json!({"call_id":call,"name":"calculator","parent_tool_id":null,"preview":"2","phase":"finished"}).to_string();
    let slots = json!([{"kind":"text","text":"first"},{"kind":"image","media_type":"image/png"}])
        .to_string();
    f.db.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,provider,tool_receipt,tool_attachments) VALUES (?1,?2,?3,9,'tool','public',?4,?5,'continuation',?6,?7)",
        params![
            tool.to_string(),
            f.source.to_string(),
            f.writer.to_string(),
            body,
            preview,
            receipt, slots
        ],
    )
    .unwrap();
    f.db.execute(
        "INSERT INTO item_images VALUES (?1,1,X'2B00')",
        [tool.to_string()],
    )
    .unwrap();
    f.db.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,provider) VALUES (?1,?2,?3,NULL,'tool','private','null',NULL,'continuation')",
        params![
            reservation.to_string(),
            f.source.to_string(),
            f.selected.to_string()
        ],
    )
    .unwrap();
    f.copy(destination).unwrap().unwrap();

    let tool_id = copy_id(destination, "item", tool).to_string();
    let (body_call, preview_call, nested, provider, copied_receipt): (String, String, String, Option<String>, String) = f.db.query_row("SELECT json_extract(body,'$.call_id'),json_extract(preview,'$.call_id'),json_extract(body,'$.detail.input.call_id'),provider,tool_receipt FROM items WHERE id=?1", [&tool_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap();
    assert_eq!(body_call, copy_id(destination, "call", call).to_string());
    assert_eq!(preview_call, body_call);
    assert_eq!(nested, call, "opaque tool payload is not a typed reference");
    assert_eq!(provider, None);
    assert_eq!(copied_receipt, receipt);
    let (index, bytes, copied_slots): (i64, Vec<u8>, String) = f.db.query_row(
        "SELECT content_index,data,tool_attachments FROM item_images JOIN items ON id=item_id WHERE item_id=?1",
        [&tool_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!((index, bytes, copied_slots), (1, vec![0x2b, 0], slots));
    let reservation_id = copy_id(destination, "item", reservation).to_string();
    let retained: bool = f.db.query_row("SELECT visibility='private' AND position IS NULL AND body='null' AND preview IS NULL AND provider IS NULL AND NOT EXISTS (SELECT 1 FROM queue WHERE item_id=i.id) FROM items i WHERE id=?1", [reservation_id], |r| r.get(0)).unwrap();
    assert!(retained);
}

#[test]
fn session_copy_replays_exact_destination_before_new_copy_admission() {
    let mut f = Fixture::new();
    let destination = SessionId::from(Uuid::from_u128(120));
    f.copy(destination).unwrap().unwrap();
    let tx = f.db.transaction().unwrap();
    let source = get_session(&tx, f.source).unwrap();
    let busy = || Err(AppError::Busy.into());
    assert_eq!(
        copy_in(&tx, &source, destination, None, busy).unwrap(),
        None
    );
    let other = SessionId::from(Uuid::from_u128(121));
    assert!(matches!(
        copy_in(&tx, &source, other, None, busy),
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        get_session(&tx, other),
        Err(AshError::App(AppError::NotFound))
    ));
}

#[test]
fn session_copy_reads_items_without_per_item_selects() {
    use super::super::tests::count_selects;
    let mut fixture = Fixture::new();
    let source = fixture.source;
    let count = |db: &mut Connection| {
        count_selects(db, |db| {
            let tx = db.transaction().unwrap();
            let session = get_session(&tx, source).unwrap();
            copy_in(&tx, &session, SessionId::new(), None, || Ok(()))
                .unwrap()
                .unwrap();
            tx.rollback().unwrap();
        })
    };
    let before = count(&mut fixture.db);
    let tx = fixture.db.transaction().unwrap();
    for order in 100..132 {
        input(&tx, source, fixture.selected, ItemId::new(), order, false);
    }
    tx.commit().unwrap();
    let after = count(&mut fixture.db);
    assert_eq!(before, after);
}
