use ash_core::{
    BranchId, Content, InputMode, Item, ItemBody, ItemId, MessageContent, MessageSource,
    ProviderData, QueueOrder, SessionId, Submission, ToolCallId, ToolOutput, ToolProgress, Turn,
    TurnId, TurnKind, TurnResult, TurnState, Usage,
};

fn turn(session_id: SessionId, branch_id: BranchId, state: TurnState) -> Turn {
    Turn {
        id: TurnId::new(),
        session_id,
        branch_id,
        created_at: "2026-01-01T00:00:00Z".into(),
        state,
    }
}

fn message(turn: &Turn, id: ItemId, position: u64, content: Vec<MessageContent>) -> Item {
    Item {
        id,
        session_id: turn.session_id,
        turn_id: turn.id,
        position,
        body: ItemBody::Message {
            source: MessageSource::User,
            content,
            submission: Some(Submission {
                original_branch_id: turn.branch_id,
                original_mode: InputMode::Followup,
                queue_order: QueueOrder(7),
                created_at: "2026-01-01T00:00:00Z".into(),
            }),
            reply_to: None,
        },
        provider: None,
    }
}

fn text(value: &str) -> MessageContent {
    MessageContent::Text { text: value.into() }
}

fn tool(turn: &Turn, position: u64) -> Item {
    Item {
        id: ItemId::new(),
        session_id: turn.session_id,
        turn_id: turn.id,
        position,
        body: ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: "example".into(),
            preview: Box::default(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"secret": "argument"}),
                result: Ok(ToolOutput::with_attachments(
                    "output",
                    vec![
                        Content::Text("attachment".into()),
                        Content::Image {
                            media_type: "image/png".into(),
                            data: vec![31, 32, 33, 34].into(),
                        },
                    ],
                )),
            },
        },
        provider: Some(ProviderData {
            tools_hash: Some("tools-hash".into()),
            route: "route".into(),
            protocol: "protocol".into(),
            model: "model".into(),
            data: serde_json::json!({"signature": "private"}),
        }),
    }
}

fn finished() -> TurnState {
    TurnState::Finished {
        execution: TurnKind::Compaction,
        parent: None,
        started_at: "2026-01-01T00:00:01Z".into(),
        finished_at: "2026-01-01T00:00:02Z".into(),
        result: TurnResult::Failed("compaction failed".into()),
        usage: Usage::default(),
        consumed_through: None,
    }
}

fn database() -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .unwrap();
    connection
        .execute_batch(crate::turn_storage::SCHEMA)
        .unwrap();
    connection
}

#[test]
fn round_trips_pending_withdrawn_and_empty_failed_compaction() {
    let mut db = database();
    let session = SessionId::new();
    let branch = BranchId::new();
    let pending_id = ItemId::new();
    let withdrawn_id = ItemId::new();
    let pending = turn(
        session,
        branch,
        TurnState::Pending {
            first_item: pending_id,
        },
    );
    let withdrawn = turn(
        session,
        branch,
        TurnState::Withdrawn {
            first_item: withdrawn_id,
            at: "2026-01-01T00:00:03Z".into(),
        },
    );
    let compaction = turn(session, branch, finished());
    let mut turns = vec![pending.clone(), withdrawn.clone(), compaction];
    let mut items = vec![
        message(&pending, pending_id, 0, vec![text("pending")]),
        message(&withdrawn, withdrawn_id, 0, vec![text("withdrawn")]),
    ];
    crate::turn_storage::write(&mut db, &turns, &items, &[]).unwrap();
    let loaded = crate::turn_storage::read(&db).unwrap();
    turns.sort_by_key(|turn| turn.id);
    items.sort_by_key(|item| item.id);
    assert_eq!(loaded.turns, turns);
    assert_eq!(loaded.items, items);
    assert!(loaded.goals.is_empty());
}

#[test]
fn staged_roundtrip_detects_same_length_image_changes() {
    use super::{import_verified, verify_roundtrip, Candidate};
    let dir = tempfile::tempdir().unwrap();
    let mut staged = rusqlite::Connection::open(dir.path().join("staged.sqlite3")).unwrap();
    let input_id = ItemId::new();
    let pending = turn(
        SessionId::new(),
        BranchId::new(),
        TurnState::Pending {
            first_item: input_id,
        },
    );
    let items = [message(
        &pending,
        input_id,
        0,
        vec![MessageContent::Image {
            media_type: "image/png".into(),
            data: vec![7, 3, 9, 1].into(),
            alt: None,
        }],
    )];
    let branches = [ash_core::TurnBranch {
        id: pending.branch_id,
        session_id: pending.session_id,
        fork: None,
        head: None,
        request: serde_json::Value::Null,
        provider_floor: None,
        next_queue: QueueOrder(8),
    }];
    let candidate = Candidate {
        turns: std::slice::from_ref(&pending),
        items: &items,
        goals: &[],
        branches: &branches,
        operations: &[],
        foundation: &crate::storage::foundation::fixture(&branches, []),
        creations: &[],
        bots: &Default::default(),
    };
    let verified = import_verified(&mut staged, &candidate).unwrap();
    assert_eq!(verified.images, 1);
    // Simulate a same-size faulty write on the fixture, retaining valid SQLite structure.
    staged
        .execute_batch(
            "DROP TRIGGER item_images_immutable; UPDATE item_images SET data=x'07030900';",
        )
        .unwrap();
    let error = verify_roundtrip(&staged, &candidate).err().unwrap();
    assert!(error
        .to_string()
        .contains("roundtrip changed the candidate"));
}

#[test]
fn images_use_content_indexes_and_blob_bytes_while_private_facts_round_trip() {
    let mut db = database();
    let execution = turn(
        SessionId::new(),
        BranchId::new(),
        TurnState::Running {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-01-01T00:00:01Z".into(),
            usage: Usage::default(),
            consumed_through: None,
        },
    );
    let input = message(
        &execution,
        ItemId::new(),
        0,
        vec![
            text("before"),
            MessageContent::Image {
                media_type: "image/png".into(),
                data: vec![11, 12, 13, 14].into(),
                alt: Some("diagram".into()),
            },
            text("between"),
            MessageContent::Image {
                media_type: "image/jpeg".into(),
                data: vec![21, 22, 23, 24].into(),
                alt: None,
            },
        ],
    );
    let tool = tool(&execution, 1);
    let mut items = vec![input.clone(), tool.clone()];
    crate::turn_storage::write(&mut db, std::slice::from_ref(&execution), &items, &[]).unwrap();
    let loaded = crate::turn_storage::read(&db).unwrap();
    items.sort_by_key(|item| item.id);
    assert_eq!(loaded.turns, vec![execution]);
    assert_eq!(loaded.items, items);
    let images = |id: ItemId| -> Vec<(i64, Vec<u8>)> {
        let mut statement = db.prepare("SELECT content_index, data FROM item_images WHERE item_id = ?1 ORDER BY content_index").unwrap();
        statement
            .query_map([id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        images(input.id),
        vec![(1, vec![11, 12, 13, 14]), (3, vec![21, 22, 23, 24])]
    );
    assert_eq!(images(tool.id), vec![(1, vec![31, 32, 33, 34])]);
    let body = |id: ItemId| -> String {
        db.query_row(
            "SELECT body FROM items WHERE id = ?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
    };
    let input_body: serde_json::Value = serde_json::from_str(&body(input.id)).unwrap();
    assert_eq!(input_body["content"][1]["data"], serde_json::json!([]));
    assert_eq!(input_body["content"][3]["data"], serde_json::json!([]));
    assert!(!body(tool.id).contains("31,32,33,34"));
}

#[test]
fn duplicate_position_rolls_back_the_entire_import() {
    let mut db = database();
    let candidate = turn(SessionId::new(), BranchId::new(), finished());
    let first = message(&candidate, ItemId::new(), 0, vec![text("first")]);
    let second = message(&candidate, ItemId::new(), 0, vec![text("second")]);
    assert!(crate::turn_storage::write(&mut db, &[candidate], &[first, second], &[]).is_err());
    let loaded = crate::turn_storage::read(&db).unwrap();
    assert!(loaded.turns.is_empty());
    assert!(loaded.items.is_empty());
}

#[test]
fn a_second_import_is_rejected_without_disturbing_the_first() {
    let mut db = database();
    let existing = turn(SessionId::new(), BranchId::new(), finished());
    crate::turn_storage::write(&mut db, std::slice::from_ref(&existing), &[], &[]).unwrap();
    let candidate = turn(existing.session_id, existing.branch_id, finished());
    assert!(crate::turn_storage::write(&mut db, &[candidate], &[], &[]).is_err());
    assert_eq!(
        crate::turn_storage::read(&db).unwrap().turns,
        vec![existing]
    );
}

#[test]
fn missing_or_cross_session_owners_are_rejected_atomically() {
    for cross_session in [false, true] {
        let mut db = database();
        let owner = turn(SessionId::new(), BranchId::new(), finished());
        let mut item = message(&owner, ItemId::new(), 0, vec![text("orphan")]);
        if cross_session {
            item.session_id = SessionId::new();
        } else {
            item.turn_id = TurnId::new();
        }
        assert!(crate::turn_storage::write(&mut db, &[owner], &[item], &[]).is_err());
        let loaded = crate::turn_storage::read(&db).unwrap();
        assert!(loaded.turns.is_empty());
        assert!(loaded.items.is_empty());
    }
}

#[test]
fn confirmed_item_body_provider_and_image_bytes_cannot_be_updated() {
    let mut db = database();
    let owner = turn(SessionId::new(), BranchId::new(), finished());
    let item = message(
        &owner,
        ItemId::new(),
        0,
        vec![MessageContent::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
            alt: Some("original".into()),
        }],
    );
    crate::turn_storage::write(
        &mut db,
        std::slice::from_ref(&owner),
        std::slice::from_ref(&item),
        &[],
    )
    .unwrap();
    let id = item.id.to_string();
    assert!(db
        .execute("UPDATE items SET body = '{}' WHERE id = ?1", [&id])
        .is_err());
    assert!(db
        .execute("UPDATE items SET provider = '{}' WHERE id = ?1", [&id])
        .is_err());
    assert!(db
        .execute(
            "UPDATE item_images SET data = x'00' WHERE item_id = ?1",
            [&id]
        )
        .is_err());
    assert!(db
        .execute("DELETE FROM item_images WHERE item_id = ?1", [&id])
        .is_err());
    assert_eq!(crate::turn_storage::read(&db).unwrap().items, vec![item]);
}

#[test]
fn goal_tombstone_active_and_completed_references_round_trip() {
    use crate::{Goal, GoalRecord, GoalState};
    use ash_core::{InvocationRef, Reference, TurnCursor};
    let mut db = database();
    let execution = turn(SessionId::new(), BranchId::new(), finished());
    let item = message(&execution, ItemId::new(), 0, vec![text("evidence")]);
    let provenance = Reference::Invocation {
        target: InvocationRef {
            session_id: execution.session_id,
            turn_id: execution.id,
            tool_item_id: ItemId::new(),
        },
    };
    let mut goals = vec![
        GoalRecord {
            session_id: SessionId::new(),
            revision: 2,
            goal: None,
            updated_by: None,
        },
        GoalRecord {
            session_id: SessionId::new(),
            revision: 3,
            goal: Some(Goal {
                content: "active".into(),
                progress: "working".into(),
                state: GoalState::Active,
            }),
            updated_by: None,
        },
        GoalRecord {
            session_id: execution.session_id,
            revision: 4,
            goal: Some(Goal {
                content: "completed".into(),
                progress: "done".into(),
                state: GoalState::Completed {
                    claim: "done".into(),
                    evidence: vec![
                        Reference::Slice {
                            session_id: execution.session_id,
                            cursor: TurnCursor::EndOfTurn {
                                turn_id: execution.id,
                            },
                        },
                        Reference::Selection {
                            session_id: execution.session_id,
                            items: vec![item.id],
                        },
                    ],
                },
            }),
            updated_by: Some(provenance),
        },
    ];
    crate::turn_storage::write(
        &mut db,
        std::slice::from_ref(&execution),
        std::slice::from_ref(&item),
        &goals,
    )
    .unwrap();
    goals.sort_by_key(|goal| goal.session_id);
    let loaded = crate::turn_storage::read(&db).unwrap();
    assert_eq!(loaded.goals, goals);
    assert_eq!(loaded.turns, vec![execution]);
    assert_eq!(loaded.items, vec![item]);
}

#[test]
fn malformed_turn_states_are_rejected_even_when_fields_are_null() {
    let db = database();
    let session = SessionId::new();
    let branch = BranchId::new();
    let pending_item = ItemId::new();
    let invalid = [
        serde_json::json!({}),
        serde_json::json!({"kind":"running", "execution":"conversation", "parent":null, "started_at":"start", "consumed_through":null}),
        serde_json::json!({"kind":"pending", "first_item":pending_item, "usage":null}),
    ];
    for state in invalid {
        assert!(db.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,'created',?4)",
            rusqlite::params![TurnId::new().to_string(), session.to_string(), branch.to_string(), state.to_string()],
        ).is_err(), "unexpectedly accepted {state}");
    }
}

#[test]
fn end_of_turn_parent_requires_an_existing_turn_in_the_same_session_at_commit() {
    for cross_session in [false, true] {
        let mut db = database();
        let parent = turn(SessionId::new(), BranchId::new(), finished());
        let session = if cross_session {
            SessionId::new()
        } else {
            parent.session_id
        };
        let child = turn(
            session,
            BranchId::new(),
            TurnState::Running {
                execution: TurnKind::Conversation,
                parent: Some(ash_core::TurnCursor::EndOfTurn { turn_id: parent.id }),
                started_at: "2026-01-01T00:00:03Z".into(),
                usage: Usage::default(),
                consumed_through: None,
            },
        );
        let tx = db.transaction().unwrap();
        if cross_session {
            tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
                rusqlite::params![parent.id.to_string(), parent.session_id.to_string(), parent.branch_id.to_string(), parent.created_at, serde_json::to_string(&parent.state).unwrap()]).unwrap();
        }
        tx.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                child.id.to_string(),
                child.session_id.to_string(),
                child.branch_id.to_string(),
                child.created_at,
                serde_json::to_string(&child.state).unwrap()
            ],
        )
        .unwrap();
        assert!(tx.commit().is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM turns", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn pending_first_input_moves_to_running_turn_in_the_same_branch() {
    let mut db = database();
    let session = SessionId::new();
    let branch = BranchId::new();
    let id = ItemId::new();
    let pending = turn(session, branch, TurnState::Pending { first_item: id });
    let running = turn(
        session,
        branch,
        TurnState::Running {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "start".into(),
            usage: Usage::default(),
            consumed_through: None,
        },
    );
    let mut item = message(&pending, id, 0, vec![text("original")]);
    crate::turn_storage::write(
        &mut db,
        &[pending.clone(), running.clone()],
        std::slice::from_ref(&item),
        &[],
    )
    .unwrap();
    let tx = db.transaction().unwrap();
    tx.execute(
        "UPDATE items SET turn_id=?1, position=1 WHERE id=?2",
        rusqlite::params![running.id.to_string(), id.to_string()],
    )
    .unwrap();
    tx.execute("DELETE FROM turns WHERE id=?1", [pending.id.to_string()])
        .unwrap();
    tx.commit().unwrap();
    item.turn_id = running.id;
    item.position = 1;
    assert_eq!(crate::turn_storage::read(&db).unwrap().items, vec![item]);
}

#[test]
fn movement_rejects_non_first_nonzero_missing_submission_and_cross_branch() {
    let mut accepted = Vec::new();
    for case in [
        "non_first",
        "nonzero",
        "missing_submission",
        "cross_branch",
        "submission_branch",
    ] {
        let mut db = database();
        let session = SessionId::new();
        let branch = BranchId::new();
        let first_id = ItemId::new();
        let pending = turn(
            session,
            branch,
            TurnState::Pending {
                first_item: first_id,
            },
        );
        let running = turn(
            session,
            if case == "cross_branch" {
                BranchId::new()
            } else {
                branch
            },
            TurnState::Running {
                execution: TurnKind::Conversation,
                parent: None,
                started_at: "start".into(),
                usage: Usage::default(),
                consumed_through: None,
            },
        );
        let mut first = message(
            &pending,
            first_id,
            u64::from(case == "nonzero"),
            vec![text("first")],
        );
        if let ItemBody::Message { submission, .. } = &mut first.body {
            if case == "missing_submission" {
                *submission = None;
            }
            if case == "submission_branch" {
                submission.as_mut().unwrap().original_branch_id = BranchId::new();
            }
        }
        let mut items = vec![first];
        let target = if case == "non_first" {
            let extra = message(&pending, ItemId::new(), 1, vec![text("extra")]);
            let id = extra.id;
            items.push(extra);
            id
        } else {
            first_id
        };
        if case == "missing_submission" {
            let tx = db.transaction().unwrap();
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;").unwrap();
            let branch_row = ash_core::TurnBranch {
                id: branch,
                session_id: session,
                fork: None,
                head: None,
                request: serde_json::Value::Null,
                provider_floor: None,
                next_queue: QueueOrder(1),
            };
            let base = crate::storage::foundation::fixture(std::slice::from_ref(&branch_row), []);
            crate::storage::foundation::write(&tx, &base).unwrap();
            tx.execute(
                "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',1)",
                rusqlite::params![branch.to_string(), session.to_string()],
            )
            .unwrap();
            for turn in [&pending, &running] {
                tx.execute("INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)", rusqlite::params![turn.id.to_string(), turn.session_id.to_string(), turn.branch_id.to_string(), turn.created_at, serde_json::to_string(&turn.state).unwrap()]).unwrap();
            }
            let mut body = serde_json::to_value(&items[0].body).unwrap();
            body.as_object_mut().unwrap().remove("submission");
            tx.execute(
                "INSERT INTO items(id,session_id,turn_id,position,body) VALUES(?1,?2,?3,0,?4)",
                rusqlite::params![
                    first_id.to_string(),
                    session.to_string(),
                    pending.id.to_string(),
                    body.to_string()
                ],
            )
            .unwrap();
            tx.commit().unwrap();
        } else {
            crate::turn_storage::write(&mut db, &[pending, running.clone()], &items, &[]).unwrap();
        }
        let tx = db.transaction().unwrap();
        if tx
            .execute(
                "UPDATE items SET turn_id=?1, position=1 WHERE id=?2",
                rusqlite::params![running.id.to_string(), target.to_string()],
            )
            .is_ok()
        {
            accepted.push(case);
        }
        tx.rollback().unwrap();
    }
    assert!(accepted.is_empty(), "accepted invalid moves: {accepted:?}");
}

#[test]
fn confirmed_text_item_cannot_be_deleted() {
    let mut db = database();
    let owner = turn(SessionId::new(), BranchId::new(), finished());
    let item = message(&owner, ItemId::new(), 0, vec![text("original")]);
    crate::turn_storage::write(
        &mut db,
        std::slice::from_ref(&owner),
        std::slice::from_ref(&item),
        &[],
    )
    .unwrap();
    let id = item.id.to_string();
    let deleted = db.execute("DELETE FROM items WHERE id=?1", [&id]);
    assert!(deleted.is_err(), "confirmed item DELETE succeeded");
    assert_eq!(crate::turn_storage::read(&db).unwrap().items, vec![item]);
}

#[test]
fn image_blob_cannot_be_replaced_with_recursive_triggers_disabled() {
    let mut db = database();
    let owner = turn(SessionId::new(), BranchId::new(), finished());
    let item = message(
        &owner,
        ItemId::new(),
        0,
        vec![MessageContent::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
            alt: None,
        }],
    );
    crate::turn_storage::write(
        &mut db,
        std::slice::from_ref(&owner),
        std::slice::from_ref(&item),
        &[],
    )
    .unwrap();
    assert!(db
        .execute(
            "INSERT OR REPLACE INTO item_images(item_id,content_index,data) VALUES(?1,0,x'ff')",
            [item.id.to_string()]
        )
        .is_err());
    assert_eq!(crate::turn_storage::read(&db).unwrap().items, vec![item]);
}

#[test]
fn confirmed_text_item_cannot_be_replaced_with_recursive_triggers_disabled() {
    let mut db = database();
    let owner = turn(SessionId::new(), BranchId::new(), finished());
    let item = message(&owner, ItemId::new(), 0, vec![text("original")]);
    crate::turn_storage::write(
        &mut db,
        std::slice::from_ref(&owner),
        std::slice::from_ref(&item),
        &[],
    )
    .unwrap();
    assert!(db.execute("INSERT OR REPLACE INTO items(id,session_id,turn_id,position,body,provider) SELECT id,session_id,turn_id,position,'{\"kind\":\"continuation_reset\"}',provider FROM items WHERE id=?1", [item.id.to_string()]).is_err());
    assert_eq!(crate::turn_storage::read(&db).unwrap().items, vec![item]);
}
