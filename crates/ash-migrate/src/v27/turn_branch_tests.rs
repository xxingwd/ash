use ash_core::{
    BranchId, Item, ItemBody, ItemId, QueueOrder, SessionId, Turn, TurnId, TurnKind, TurnResult,
    TurnState, Usage,
};
use rusqlite::Connection;

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    db.execute_batch(crate::turn_storage::SCHEMA).unwrap();
    db
}

fn execution(session_id: SessionId, branch_id: BranchId, running: bool) -> Turn {
    let state = if running {
        TurnState::Running {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-01-01T00:00:01Z".into(),
            usage: Usage::default(),
            consumed_through: None,
        }
    } else {
        TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-01-01T00:00:01Z".into(),
            finished_at: "2026-01-01T00:00:02Z".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        }
    };
    Turn {
        id: TurnId::new(),
        session_id,
        branch_id,
        created_at: "2026-01-01T00:00:00Z".into(),
        state,
    }
}

fn item(owner: &Turn, position: u64) -> Item {
    Item {
        id: ItemId::new(),
        session_id: owner.session_id,
        turn_id: owner.id,
        position,
        body: ItemBody::Reasoning {
            text: "confirmed".into(),
            elapsed_seconds: 2,
        },
        provider: None,
    }
}

fn branch(session_id: SessionId, id: BranchId) -> ash_core::TurnBranch {
    ash_core::TurnBranch {
        id,
        session_id,
        fork: None,
        head: None,
        request: serde_json::json!({"model":"private-model", "nested":{"temperature":0.25}}),
        provider_floor: None,
        next_queue: QueueOrder(11),
    }
}

fn write_candidate(
    db: &mut Connection,
    turns: &[Turn],
    items: &[Item],
    branches: &[ash_core::TurnBranch],
) -> crate::storage::Result<()> {
    crate::turn_storage::write_candidate(
        db,
        &crate::turn_storage::Candidate {
            turns,
            items,
            branches,
            goals: &[],
            operations: &[],
            foundation: &crate::storage::foundation::fixture(
                branches,
                turns.iter().map(|turn| turn.session_id),
            ),
            creations: &[],
            bots: &crate::bot_migration::TargetBots::default(),
        },
    )
}

#[test]
fn branches_round_trip_empty_running_and_precise_fixed_boundaries() {
    use ash_core::{TurnCursor, TurnHead};
    let mut db = database();
    let session = SessionId::new();
    let root_id = BranchId::new();
    let running_id = BranchId::new();
    let fixed = execution(session, root_id, false);
    let evidence = item(&fixed, 0);
    let running = execution(session, running_id, true);
    let mut root = branch(session, root_id);
    root.head = Some(TurnHead::Fixed {
        cursor: TurnCursor::EndOfTurn { turn_id: fixed.id },
    });
    let mut partial = branch(session, BranchId::new());
    let cursor = TurnCursor::ThroughItem {
        turn_id: fixed.id,
        item_id: evidence.id,
    };
    partial.fork = Some(cursor);
    partial.head = Some(TurnHead::Fixed { cursor });
    partial.provider_floor = Some(ash_core::ProviderBoundary::ThroughItem {
        turn_id: fixed.id,
        item_id: evidence.id,
    });
    partial.next_queue = QueueOrder(42);
    let mut active = branch(session, running_id);
    active.head = Some(TurnHead::Running {
        turn_id: running.id,
    });
    active.provider_floor = Some(ash_core::ProviderBoundary::ThroughTurn {
        turn_id: running.id,
    });
    let empty = branch(SessionId::new(), BranchId::new());
    let mut branches = vec![partial, root, active, empty];
    let mut turns = vec![running, fixed];
    let items = vec![evidence];
    write_candidate(&mut db, &turns, &items, &branches).unwrap();
    let snapshot = crate::turn_storage::read(&db).unwrap();
    branches.sort_by_key(|b| b.id);
    turns.sort_by_key(|t| t.id);
    assert_eq!(snapshot.branches, branches);
    assert_eq!(snapshot.turns, turns);
    assert_eq!(snapshot.items, items);
    assert!(snapshot.goals.is_empty());
    assert!(snapshot.operations.is_empty());
}

#[test]
fn dangling_and_cross_session_branch_heads_abort_the_whole_candidate() {
    use ash_core::{TurnCursor, TurnHead};
    for cross_session in [false, true] {
        let mut db = database();
        let session = SessionId::new();
        let owner = execution(session, BranchId::new(), false);
        let mut b = branch(
            if cross_session {
                SessionId::new()
            } else {
                session
            },
            owner.branch_id,
        );
        b.head = Some(TurnHead::Fixed {
            cursor: TurnCursor::EndOfTurn {
                turn_id: if cross_session {
                    owner.id
                } else {
                    TurnId::new()
                },
            },
        });
        assert!(write_candidate(&mut db, &[owner], &[], &[b]).is_err());
        let snapshot = crate::turn_storage::read(&db).unwrap();
        assert!(snapshot.turns.is_empty());
        assert!(snapshot.branches.is_empty());
    }
}

#[test]
fn through_item_cursor_must_refer_to_an_item_owned_by_its_turn() {
    use ash_core::{TurnCursor, TurnHead};
    let mut db = database();
    let session = SessionId::new();
    let id = BranchId::new();
    let owner = execution(session, id, false);
    let other = execution(session, id, false);
    let evidence = item(&other, 0);
    let mut b = branch(session, id);
    b.head = Some(TurnHead::Fixed {
        cursor: TurnCursor::ThroughItem {
            turn_id: owner.id,
            item_id: evidence.id,
        },
    });
    assert!(write_candidate(&mut db, &[owner, other], &[evidence], &[b]).is_err());
    let snapshot = crate::turn_storage::read(&db).unwrap();
    assert!(snapshot.turns.is_empty());
    assert!(snapshot.items.is_empty());
    assert!(snapshot.branches.is_empty());
}

#[test]
fn branch_head_kind_must_match_running_or_finished_turn_status() {
    use ash_core::{TurnCursor, TurnHead};
    for running in [false, true] {
        let mut db = database();
        let session = SessionId::new();
        let id = BranchId::new();
        let owner = execution(session, id, running);
        let mut b = branch(session, id);
        b.head = Some(if running {
            TurnHead::Fixed {
                cursor: TurnCursor::EndOfTurn { turn_id: owner.id },
            }
        } else {
            TurnHead::Running { turn_id: owner.id }
        });
        assert!(write_candidate(&mut db, &[owner], &[], &[b]).is_err());
        assert!(crate::turn_storage::read(&db).unwrap().turns.is_empty());
    }
}

#[test]
fn converts_source_request_queue_and_provider_floor_to_real_finished_boundary() {
    use crate::legacy::MessageResult;
    use crate::legacy::{Branch, Message};
    use ash_core::{MessageId, TurnCursor, TurnHead};
    let mut source = Branch::root(BranchId::new(), SessionId::new());
    let mut compaction =
        Message::compaction(MessageId::new(), &source, "2026-01-01T00:00:00Z".into());
    compaction
        .finish(
            MessageResult::Failed("before output".into()),
            "2026-01-01T00:00:01Z".into(),
            Usage::default(),
        )
        .unwrap();
    source.head_message_id = Some(compaction.id);
    let messages = vec![compaction.clone()];
    let branches = vec![source.clone()];
    let converted = crate::turn_migration::convert(&messages, &branches).unwrap();
    let request = serde_json::json!({"model":"private-model", "nested":{"top_p":0.75}});
    let mut metadata = crate::branch_migration::BranchMetadata {
        id: source.id,
        request: request.clone(),
        provider_floor: -1,
        next_queue: 17,
    };
    let depths = vec![(compaction.id, Some(0), None)];
    let no_floor = crate::branch_migration::convert(
        &branches,
        std::slice::from_ref(&metadata),
        &messages,
        &depths,
        &converted,
    )
    .unwrap();
    assert_eq!(no_floor[0].provider_floor, None);
    assert_eq!(no_floor[0].request, request);
    assert_eq!(no_floor[0].next_queue, QueueOrder(17));
    let expected = TurnCursor::EndOfTurn {
        turn_id: converted.turns[0].id,
    };
    assert_eq!(no_floor[0].head, Some(TurnHead::Fixed { cursor: expected }));
    metadata.provider_floor = 0;
    let floor =
        crate::branch_migration::convert(&branches, &[metadata], &messages, &depths, &converted)
            .unwrap();
    assert_eq!(
        floor[0].provider_floor,
        Some(ash_core::ProviderBoundary::ThroughTurn {
            turn_id: converted.turns[0].id
        })
    );
    assert_eq!(converted.turns.len(), 1);
    assert!(converted.items.is_empty());
}

#[test]
fn conversion_rejects_next_queue_not_greater_than_branch_submission_order() {
    use crate::legacy::{Branch, Message};
    use ash_core::{Input, MessageId};
    let source = Branch::root(BranchId::new(), SessionId::new());
    let input = Message::input(
        MessageId::new(),
        source.session_id,
        source.id,
        Input::user("queued"),
        QueueOrder(4),
        "submitted".into(),
    );
    let messages = vec![input.clone()];
    let branches = vec![source.clone()];
    let converted = crate::turn_migration::convert(&messages, &branches).unwrap();
    let metadata = crate::branch_migration::BranchMetadata {
        id: source.id,
        request: serde_json::json!({}),
        provider_floor: -1,
        next_queue: 4,
    };
    assert!(crate::branch_migration::convert(
        &branches,
        &[metadata],
        &messages,
        &[(input.id, None, None)],
        &converted
    )
    .is_err());
}

#[test]
fn source_floor_distinguishes_claimed_input_from_running_whole_turn() {
    use crate::legacy::{Branch, Message};
    use ash_core::{Input, MessageId, ProviderBoundary};
    let mut source = Branch::root(BranchId::new(), SessionId::new());
    let mut input = Message::input(
        MessageId::new(),
        source.session_id,
        source.id,
        Input::user("start"),
        QueueOrder(1),
        "submitted".into(),
    );
    let running = source
        .claim(&mut input, MessageId::new(), "2026-01-01T00:00:00Z".into())
        .unwrap();
    let messages = vec![input.clone(), running.clone()];
    let branches = vec![source.clone()];
    let converted = crate::turn_migration::convert(&messages, &branches).unwrap();
    let mut metadata = crate::branch_migration::BranchMetadata {
        id: source.id,
        request: serde_json::json!({}),
        provider_floor: 0,
        next_queue: 2,
    };
    let depths = [
        (input.id, Some(0), None),
        (running.id, Some(1), Some(input.id)),
    ];
    let from_input = crate::branch_migration::convert(
        &branches,
        std::slice::from_ref(&metadata),
        &messages,
        &depths,
        &converted,
    )
    .unwrap();
    assert_eq!(
        from_input[0].provider_floor,
        Some(ProviderBoundary::ThroughItem {
            turn_id: converted.turns[0].id,
            item_id: uuid::Uuid::from(input.id).into(),
        })
    );
    metadata.provider_floor = 1;
    let from_running =
        crate::branch_migration::convert(&branches, &[metadata], &messages, &depths, &converted)
            .unwrap();
    assert_eq!(
        from_running[0].provider_floor,
        Some(ProviderBoundary::ThroughTurn {
            turn_id: converted.turns[0].id
        })
    );
}

#[test]
fn turn_owner_branch_must_exist_in_the_same_session() {
    for cross_session in [false, true] {
        let mut db = database();
        let session = SessionId::new();
        let owner_id = BranchId::new();
        let owner = execution(session, owner_id, false);
        let unrelated = branch(
            if cross_session {
                SessionId::new()
            } else {
                session
            },
            if cross_session {
                owner_id
            } else {
                BranchId::new()
            },
        );
        assert!(write_candidate(&mut db, &[owner], &[], &[unrelated]).is_err());
        let snapshot = crate::turn_storage::read(&db).unwrap();
        assert!(snapshot.turns.is_empty());
        assert!(snapshot.branches.is_empty());
    }
}
