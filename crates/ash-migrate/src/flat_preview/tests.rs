use super::*;

fn fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let lock = LockedDirectory::acquire(directory.path()).unwrap();
    let source = Connection::open(lock.path().join(FLAT_PREVIEW_DATABASE)).unwrap();
    source.execute_batch(V0).unwrap();
    source.execute_batch("INSERT INTO projects(id,directory) VALUES ('p','/fixture');
        BEGIN;
        INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
        VALUES ('s','p','s','b','fixture','{}','1','1','{}');
        INSERT INTO branches(id,session_id) VALUES ('b','s');
        INSERT INTO branch_marks VALUES ('b',1,'closed','x','done');
        COMMIT;").unwrap();
    directory
}

#[test]
fn migrates_only_the_preview_and_preserves_unknown_duration() {
    let directory = fixture();
    let preview = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("saved.sqlite3");
    let before = std::fs::read(&preview).unwrap();
    let report = migrate_flat_preview(directory.path(), None).unwrap();
    assert!(!report.applied);
    assert_eq!(report.steps, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]);
    assert_eq!(std::fs::read(&preview).unwrap(), before);
    assert!(
        migrate_flat_preview(directory.path(), Some(&backup))
            .unwrap()
            .applied
    );
    let upgraded = Connection::open(&preview).unwrap();
    verify_flat_preview(&upgraded).unwrap();
    assert_eq!(
        upgraded
            .query_row("SELECT result,elapsed_ms FROM branch_marks", [], |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?
            )))
            .unwrap(),
        ("done".into(), None)
    );
    verify(&Connection::open(&backup).unwrap(), 0).unwrap();
    assert!(!directory.path().join("ash.sqlite3").exists());
}

#[test]
fn refuses_an_existing_backup_without_replacing_source() {
    let directory = fixture();
    let preview = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("existing.bin");
    std::fs::write(&backup, b"existing").unwrap();
    assert!(matches!(
        migrate_flat_preview(directory.path(), Some(&backup)),
        Err(InspectionError::Backup)
    ));
    verify(&Connection::open(&preview).unwrap(), 0).unwrap();
    assert_eq!(std::fs::read(&backup).unwrap(), b"existing");
}

#[test]
fn preserves_committed_image_bytes_and_requires_original_slots_for_new_images() {
    let directory = fixture();
    let preview = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("saved.sqlite3");
    let old = Connection::open(&preview).unwrap();
    old.execute_batch(r#"
        INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview) VALUES
            ('old','s','b','message','public','{"source":"user","content":[{"kind":"image"},{"kind":"image"}]}','{}'),
            ('new','s','b','message','public','{"source":"user","content":[{"kind":"image"},{"kind":"image"}]}','{}');
        INSERT INTO item_images VALUES ('old',0,X'012345');
        UPDATE items SET position=2 WHERE id='old';
    "#).unwrap();
    drop(old);
    migrate_flat_preview(directory.path(), Some(&backup)).unwrap();
    let current = Connection::open(&preview).unwrap();
    verify_flat_preview(&current).unwrap();
    let image: Vec<u8> = current
        .query_row(
            "SELECT data FROM item_images WHERE item_id='old'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(image, [0x01, 0x23, 0x45]);
    current
        .execute(
            "INSERT INTO item_images VALUES ('new',0,zeroblob(8388608))",
            [],
        )
        .unwrap();
    assert!(current
        .execute(
            "INSERT INTO item_images VALUES ('new',1,zeroblob(8388609))",
            []
        )
        .is_err());
    assert!(current
        .execute("INSERT INTO item_images VALUES ('old',1,X'01')", [])
        .is_err());
    assert!(current
        .execute("INSERT INTO item_images VALUES ('new',2,X'01')", [])
        .is_err());
    assert!(current
        .execute("UPDATE item_images SET data=X'01' WHERE item_id='old'", [])
        .is_err());
    current
        .execute(
            "INSERT INTO preferences VALUES ('ui.fixture','\"enabled\"')",
            [],
        )
        .unwrap();
}

#[test]
fn v1_tool_arguments_do_not_become_v2_receipts() {
    let directory = fixture();
    let preview = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("v1.sqlite3");
    let old = Connection::open(&preview).unwrap();
    apply_step(&old, 1).unwrap();
    old.execute_batch(
        r#"
        INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
        VALUES ('tool','s','b',2,'tool','public','{"detail":{"input":{"path":"/untrusted"}}}','{}');
    "#,
    )
    .unwrap();
    drop(old);
    let report = migrate_flat_preview(directory.path(), Some(&backup)).unwrap();
    assert_eq!(report.steps, [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]);
    verify(&Connection::open(&backup).unwrap(), 1).unwrap();
    let current = Connection::open(&preview).unwrap();
    verify_flat_preview(&current).unwrap();
    let (body, receipt): (String, Option<String>) = current
        .query_row(
            "SELECT body,tool_receipt FROM items WHERE id='tool'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(body.contains("/untrusted"));
    assert_eq!(receipt, None);
}

#[test]
fn v5_to_v6_preserves_confirmed_tools_and_checks_new_image_slots() {
    let directory = fixture();
    let path = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("before-v6.sqlite3");
    let body = r#"{"call_id":"fixture","name":"read","member":{"index":0,"count":1},"detail":{"input":{},"result":{"kind":"output","text":"original"}}}"#;
    let old = Connection::open(&path).unwrap();
    for step in 1..=5 {
        apply_step(&old, step).unwrap();
    }
    old.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
         VALUES ('old','s','b',2,'tool','public',?1,'{}')",
        [body],
    )
    .unwrap();
    drop(old);

    let report = migrate_flat_preview(directory.path(), Some(&backup)).unwrap();
    assert_eq!(report.steps, [6, 7, 8, 9, 10, 11, 12, 13]);
    let original = Connection::open(&backup).unwrap();
    verify(&original, 5).unwrap();
    let current = Connection::open(&path).unwrap();
    verify_flat_preview(&current).unwrap();
    let (actual, slots): (String, String) = current
        .query_row(
            "SELECT body,tool_attachments FROM items WHERE id='old'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(actual, body);
    assert_eq!(slots, "[]");
    assert!(current
        .execute("UPDATE items SET tool_attachments='[]' WHERE id='old'", [])
        .is_err());
    assert!(current
        .execute("INSERT INTO item_images VALUES ('old',0,X'01')", [])
        .is_err());

    current.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview,tool_attachments)
         VALUES ('new','s','b',3,'tool','public',?1,'{}',?2)",
        [body, r#"[{"kind":"text","text":"part"},{"kind":"image","media_type":"image/png"}]"#],
    ).unwrap();
    assert!(current
        .execute("INSERT INTO item_images VALUES ('new',0,X'01')", [])
        .is_err());
    current
        .execute("INSERT INTO item_images VALUES ('new',1,X'00FF')", [])
        .unwrap();
    drop(current);
    let reopened = Connection::open(&path).unwrap();
    let bytes: Vec<u8> = reopened
        .query_row(
            "SELECT data FROM item_images WHERE item_id='new' AND content_index=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bytes, [0, 255]);
}

#[test]
fn v7_to_v8_leaves_existing_boundary_and_provider_bytes_unchanged() {
    let directory = fixture();
    let path = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("before-v8.sqlite3");
    let old = Connection::open(&path).unwrap();
    for step in 1..=7 {
        apply_step(&old, step).unwrap();
    }
    let body = r#"{ "execution":"fixture", "consumed":1, "public_atoms":1, "reset":false, "ends_response":true }"#;
    let provider = "[ ]";
    old.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,provider)
        VALUES('boundary','s','b',2,'provider_response','private',?1,?2)",
        [body, provider],
    )
    .unwrap();
    drop(old);
    assert_eq!(
        migrate_flat_preview(directory.path(), Some(&backup))
            .unwrap()
            .steps,
        [8, 9, 10, 11, 12, 13]
    );
    verify(&Connection::open(backup).unwrap(), 7).unwrap();
    let db = Connection::open(path).unwrap();
    verify_flat_preview(&db).unwrap();
    let (stored_body,stored_provider,new_fields_empty): (String,String,bool) = db.query_row(
        "SELECT body,provider,response_budget IS NULL AND imported_provider IS NULL FROM items WHERE id='boundary'",[],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(
        (stored_body, stored_provider, new_fields_empty),
        (body.into(), provider.into(), true)
    );
}

fn context_v2_fixture(db: &Connection, execution: uuid::Uuid) -> serde_json::Value {
    use ash_core::{ContextRecord, ContextUpdate, InstructionFile};
    apply_step(db, 1).unwrap();
    apply_step(db, 2).unwrap();
    let update = ContextRecord::new(ContextUpdate::Instructions {
        files: vec![InstructionFile {
            path: "/fixture/AGENTS.md".into(),
            body: "frozen non-current text".into(),
        }],
    });
    db.execute_batch(r#"INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
        VALUES ('input','s','b',2,'message','public','{"source":"user","submission":{"original_branch_id":"b"}}','{}');"#).unwrap();
    db.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
        VALUES ('observation','s','b',3,'context','public',?1,'\"context preview\"')",
        [serde_json::json!({"execution":execution,"update":update}).to_string()],
    )
    .unwrap();
    serde_json::to_value(update).unwrap()
}

#[test]
fn v2_workspace_observation_acquires_its_claim_anchor_without_changing_frozen_text() {
    let directory = fixture();
    let source = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("v2.sqlite3");
    let execution = uuid::Uuid::new_v4();
    let old = Connection::open(&source).unwrap();
    let update = context_v2_fixture(&old, execution);
    old.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id) VALUES ('b',4,'input_accepted',?1)", [execution.to_string()]).unwrap();
    drop(old);
    assert_eq!(
        migrate_flat_preview(directory.path(), Some(&backup))
            .unwrap()
            .steps,
        [3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]
    );
    verify(&Connection::open(backup).unwrap(), 2).unwrap();
    let current = Connection::open(source).unwrap();
    verify_flat_preview(&current).unwrap();
    let (body, preview, position): (String, String, i64) = current.query_row(
        "SELECT body,preview,position FROM items WHERE id='observation' AND session_id='s' AND branch_id='b'", [],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({
            "execution":execution,"at":{"kind":"initial","claimed_position":"2"},
            "effect":{"kind":"updates","updates":[update],"reset_continuation":false},
        })
    );
    assert_eq!((preview.as_str(), position), ("\"context preview\"", 3));
    assert!(current
        .execute("UPDATE items SET body='{}' WHERE id='observation'", [])
        .is_err());
}

#[test]
fn cannot_migrate_workspace_observation_bound_to_a_different_execution() {
    let directory = fixture();
    let source = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("v2.sqlite3");
    let old = Connection::open(&source).unwrap();
    context_v2_fixture(&old, uuid::Uuid::new_v4());
    old.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id) VALUES ('b',4,'input_accepted',?1)", [uuid::Uuid::new_v4().to_string()]).unwrap();
    drop(old);
    let before = std::fs::read(&source).unwrap();
    assert!(matches!(
        migrate_flat_preview(directory.path(), Some(&backup)),
        Err(InspectionError::Upgrade)
    ));
    assert_eq!(std::fs::read(source).unwrap(), before);
    assert!(!backup.exists());
}

#[test]
fn v2_unaccepted_observation_remains_unaccepted_after_upgrade() {
    for closed in [false, true] {
        let directory = fixture();
        let source = directory.path().join(FLAT_PREVIEW_DATABASE);
        let backup = directory.path().join("v2.sqlite3");
        let execution = uuid::Uuid::new_v4();
        let old = Connection::open(&source).unwrap();
        context_v2_fixture(&old, execution);
        if closed {
            old.execute(
                "INSERT INTO branch_marks(branch_id,position,kind,execution_id,result)
                VALUES ('b',4,'closed',?1,'cancelled')",
                [execution.to_string()],
            )
            .unwrap();
        } else {
            old.execute("UPDATE sessions SET execution_id=?1,execution_branch_id='b',started_at='2' WHERE id='s'",
                [execution.to_string()]).unwrap();
        }
        drop(old);
        migrate_flat_preview(directory.path(), Some(&backup)).unwrap();
        let current = Connection::open(source).unwrap();
        verify_flat_preview(&current).unwrap();
        let accepted: bool = current
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM branch_marks WHERE kind='input_accepted')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!accepted);
    }
}

#[test]
fn v3_upgrade_leaves_frozen_initial_context_bytes_unchanged() {
    let directory = fixture();
    let source = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("v3.sqlite3");
    let execution = uuid::Uuid::new_v4();
    let old = Connection::open(&source).unwrap();
    context_v2_fixture(&old, execution);
    old.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id) VALUES ('b',4,'input_accepted',?1)", [execution.to_string()]).unwrap();
    let tx = old.unchecked_transaction().unwrap();
    apply_step(&tx, 3).unwrap();
    tx.commit().unwrap();
    let body = |db: &Connection| -> String {
        db.query_row("SELECT body FROM items WHERE id='observation'", [], |r| {
            r.get(0)
        })
        .unwrap()
    };
    let frozen = body(&old);
    drop(old);
    let report = migrate_flat_preview(directory.path(), Some(&backup)).unwrap();
    assert_eq!(report.steps, [4, 5, 6, 7, 8, 9, 10, 11, 12, 13]);
    let current = Connection::open(source).unwrap();
    let original = Connection::open(backup).unwrap();
    verify_flat_preview(&current).unwrap();
    verify(&original, 3).unwrap();
    assert_eq!(body(&current), frozen);
    assert_eq!(body(&original), frozen);
}

#[test]
fn v3_upgrade_refuses_an_anchor_not_defined_in_v3() {
    let directory = fixture();
    let source = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("v3.sqlite3");
    let old = Connection::open(&source).unwrap();
    for step in 1..=3 {
        apply_step(&old, step).unwrap();
    }
    let body = serde_json::json!({"execution":uuid::Uuid::new_v4(),
        "at":{"kind":"inbox","received_mark_position":"1"},
        "effect":{"kind":"updates","updates":[],"reset_continuation":false}});
    old.execute(
        "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
        VALUES ('observation','s','b',2,'context','public',?1,'{}')",
        [body.to_string()],
    )
    .unwrap();
    drop(old);
    let before = std::fs::read(&source).unwrap();
    assert!(matches!(
        migrate_flat_preview(directory.path(), Some(&backup)),
        Err(InspectionError::Upgrade)
    ));
    assert_eq!(std::fs::read(source).unwrap(), before);
    assert!(!backup.exists());
}

#[test]
fn v4_inbox_must_match_its_receipt_to_upgrade_without_rewriting() {
    use ash_core::{ContextRecord, ContextUpdate};
    for same_execution in [true, false] {
        let directory = fixture();
        let source = directory.path().join(FLAT_PREVIEW_DATABASE);
        let backup = directory.path().join("v4.sqlite3");
        let old = Connection::open(&source).unwrap();
        for step in 1..=4 {
            apply_step(&old, step).unwrap();
        }
        let receipt = uuid::Uuid::new_v4();
        let execution = if same_execution {
            receipt
        } else {
            uuid::Uuid::new_v4()
        };
        let body = serde_json::json!({"execution":execution,
            "at":{"kind":"inbox","received_mark_position":"2"},
            "effect":{"kind":"updates","updates":[ContextRecord::new(ContextUpdate::Instructions { files: vec![] })],"reset_continuation":true}
        }).to_string();
        old.execute("INSERT INTO branch_marks(branch_id,position,kind,execution_id) VALUES ('b',2,'inputs_received',?1)", [receipt.to_string()]).unwrap();
        old.execute(
            "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
            VALUES ('inbox','s','b',3,'context','public',?1,'{}')",
            [&body],
        )
        .unwrap();
        drop(old);
        let before = std::fs::read(&source).unwrap();
        let result = migrate_flat_preview(directory.path(), Some(&backup));
        if same_execution {
            assert_eq!(result.unwrap().steps, [5, 6, 7, 8, 9, 10, 11, 12, 13]);
            for path in [&source, &backup] {
                let db = Connection::open(path).unwrap();
                let stored: String = db
                    .query_row("SELECT body FROM items WHERE id='inbox'", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(stored, body);
            }
        } else {
            assert!(matches!(result, Err(InspectionError::Upgrade)));
            assert_eq!(std::fs::read(source).unwrap(), before);
            assert!(!backup.exists());
        }
    }
}

#[test]
fn v11_to_v12_preserves_matching_item_origins_and_leaves_other_rows_untouched() {
    let directory = fixture();
    let path = directory.path().join(FLAT_PREVIEW_DATABASE);
    let old = Connection::open(&path).unwrap();
    for step in 1..=11 {
        apply_step(&old, step).unwrap();
    }
    old.execute_batch(r#"
        INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview) VALUES
            ('agent','s','b',2,'message','public',
                '{ "source": "agent", "origin": { "kind": "item", "target": { "session_id": "11111111-1111-4111-8111-111111111111", "item_id": "22222222-2222-4222-8222-222222222222", "content_index": 0 } }, "submission": {}, "content": [] }',
                '{"source":"agent","origin":{"target":{"item_id":"22222222-2222-4222-8222-222222222222","content_index":0,"session_id":"11111111-1111-4111-8111-111111111111"},"kind":"item"},"submission":{},"content":[]}'),
            ('agent-whole','s','b',3,'message','public',
                '{"source":"agent","origin":{"kind":"item","target":{"session_id":"11111111-1111-4111-8111-111111111111","item_id":"33333333-3333-4333-8333-333333333333"}},"submission":{},"content":[]}',
                '{"source":"agent","origin":{"kind":"item","target":{"session_id":"11111111-1111-4111-8111-111111111111","item_id":"33333333-3333-4333-8333-333333333333"}},"submission":{},"content":[]}'),
            ('user','s','b',4,'message','public','{"source":"user","submission":{},"content":[]}','{"source":"user","submission":{},"content":[]}'),
            ('error','s','b',5,'error','public','interrupted','interrupted');
    "#)
    .unwrap();
    let rows = |db: &Connection| {
        let mut stmt = db
            .prepare("SELECT id,kind,body,preview FROM items ORDER BY id")
            .unwrap();
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let before = rows(&old);
    let schema_before = schema(&old).unwrap();
    let changes = old.total_changes();

    apply_step(&old, 12).unwrap();

    assert_eq!(old.total_changes(), changes);
    assert_eq!(schema(&old).unwrap(), schema_before);
    assert_eq!(rows(&old), before);
    verify(&old, 12).unwrap();
}

#[test]
fn v11_to_v12_refuses_invalid_or_mismatched_agent_origins_without_replacing_source() {
    let session = "11111111-1111-4111-8111-111111111111";
    let item = "22222222-2222-4222-8222-222222222222";
    let other_item = "33333333-3333-4333-8333-333333333333";
    let execution = "44444444-4444-4444-8444-444444444444";
    let tool = "55555555-5555-4555-8555-555555555555";
    let item_origin = serde_json::json!({
        "kind":"item",
        "target":{"session_id":session,"item_id":item}
    });
    let agent = |origin: serde_json::Value| {
        serde_json::json!({"source":"agent","origin":origin,"submission":{},"content":[]})
            .to_string()
    };
    let cases = [
        (
            "mismatched origins",
            agent(item_origin.clone()),
            agent(serde_json::json!({
                "kind":"item",
                "target":{"session_id":session,"item_id":other_item}
            })),
        ),
        (
            "invocation in v11",
            agent(serde_json::json!({
                "kind":"invocation",
                "target":{"session_id":session,"execution_id":execution,"tool_item_id":tool}
            })),
            agent(serde_json::json!({
                "kind":"invocation",
                "target":{"session_id":session,"execution_id":execution,"tool_item_id":tool}
            })),
        ),
        (
            "malformed item origin",
            agent(serde_json::json!({
                "kind":"item",
                "target":{"session_id":session,"item_id":item,"content_index":-1}
            })),
            agent(serde_json::json!({
                "kind":"item",
                "target":{"session_id":session,"item_id":item,"content_index":-1}
            })),
        ),
        (
            "missing preview origin",
            agent(item_origin.clone()),
            r#"{"source":"agent","submission":{},"content":[]}"#.into(),
        ),
        (
            "preview-only agent",
            r#"{"source":"user","submission":{},"content":[]}"#.into(),
            agent(item_origin),
        ),
    ];

    for (name, body, preview) in cases {
        let directory = fixture();
        let path = directory.path().join(FLAT_PREVIEW_DATABASE);
        let backup = directory.path().join("before-v12.sqlite3");
        let old = Connection::open(&path).unwrap();
        for step in 1..=11 {
            apply_step(&old, step).unwrap();
        }
        old.execute(
            "INSERT INTO items(id,session_id,branch_id,position,kind,visibility,body,preview)
             VALUES('agent','s','b',2,'message','public',?1,?2)",
            [&body, &preview],
        )
        .unwrap();
        drop(old);
        let before = std::fs::read(&path).unwrap();

        let result = migrate_flat_preview(directory.path(), Some(&backup));

        assert!(
            matches!(&result, Err(InspectionError::Upgrade)),
            "{name}: {result:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{name}");
        assert!(!backup.exists(), "{name}");
    }
}

#[test]
fn v12_to_v13_preserves_existing_bytes_and_only_admits_declared_completion_image_slots() {
    let directory = fixture();
    let path = directory.path().join(FLAT_PREVIEW_DATABASE);
    let backup = directory.path().join("v12.sqlite3");
    let old = Connection::open(&path).unwrap();
    for step in 1..=12 {
        apply_step(&old, step).unwrap();
    }
    old.execute_batch(r#"
        INSERT INTO items(id,session_id,branch_id,kind,visibility,body,preview) VALUES
          ('user','s','b','message','public','{"source":"user","content":[{"kind":"image"}]}','{}'),
          ('report','s','b','message','public','{ "source":"agent_finished", "content":[{"kind":"text"},{"kind":"image"},{"kind":"text"}] }','{}');
        INSERT INTO item_images VALUES ('user',0,X'CAFE');
        UPDATE items SET position=2 WHERE id='user';
    "#).unwrap();
    assert!(old
        .execute("INSERT INTO item_images VALUES('report',1,X'0123')", [])
        .is_err());
    drop(old);
    let report = migrate_flat_preview(directory.path(), Some(&backup)).unwrap();
    assert_eq!(report.steps, [13]);
    let original = Connection::open(&backup).unwrap();
    verify(&original, 12).unwrap();
    let current = Connection::open(&path).unwrap();
    verify_flat_preview(&current).unwrap();
    let facts = |db: &Connection| {
        db.query_row("SELECT body, (SELECT data FROM item_images WHERE item_id='user') FROM items WHERE id='report'",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Vec<u8>>(1)?))).unwrap()
    };
    assert_eq!(facts(&current), facts(&original));
    current
        .execute("INSERT INTO item_images VALUES('report',1,X'0123')", [])
        .unwrap();
    assert!(current
        .execute("INSERT INTO item_images VALUES('report',0,X'0123')", [])
        .is_err());
    assert!(current
        .execute("INSERT INTO item_images VALUES('report',3,X'0123')", [])
        .is_err());
}
