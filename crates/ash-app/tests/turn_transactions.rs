use ash_agent::AgentConfig;
use ash_app::{
    turns::{self, Admission, Confirmation, SubmissionRequest},
    Project, Session,
};
use ash_core::{
    BranchId, Content, Input, InputMode, Item, ItemBody, ItemId, MessageContent, MessageSource,
    ModelId, ProjectId, SessionId, TurnCursor, TurnId, TurnResult, TurnState, Usage,
};
use rusqlite::Connection;

fn facts() -> (Project, Session) {
    let project = Project {
        id: ProjectId::new(),
        directory: "/fixture/not-accessed".into(),
        name: Some("project".into()),
        archived: false,
    };
    let id = SessionId::new();
    let session = Session {
        id,
        project_id: project.id,
        parent_id: None,
        root_id: id,
        selected_branch_id: BranchId::new(),
        name: "session".into(),
        title: None,
        config: AgentConfig::new(ModelId::new("test/model"), None, None),
        archived: false,
        revision: 0,
        origin: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
    };
    (project, session)
}

fn database() -> (Connection, Session) {
    let mut db = Connection::open_in_memory().unwrap();
    let (project, session) = facts();
    turns::initialize(&mut db, &project, &session).unwrap();
    (db, session)
}

fn request(branch_id: BranchId, mode: InputMode, text: &str) -> SubmissionRequest {
    SubmissionRequest {
        branch_id,
        item_id: ItemId::new(),
        turn_id: TurnId::new(),
        input: Input::user(text),
        source: MessageSource::User,
        mode,
        reply_to: None,
        created_at: "2026-01-01T00:00:01Z".into(),
    }
}

fn output(session: &Session, turn_id: TurnId, position: u64) -> Item {
    Item {
        id: ItemId::new(),
        session_id: session.id,
        turn_id,
        position,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "answer".into(),
            }],
            submission: None,
            reply_to: None,
        },
        provider: None,
    }
}

fn usage() -> Usage {
    Usage {
        input_tokens: 12,
        output_tokens: 8,
        generation_ms: 7,
    }
}

#[test]
fn submit_round_trips_images_and_withdrawn_replays_never_start() {
    let (mut db, session) = database();
    let mut input = request(session.selected_branch_id, InputMode::Followup, "original");
    input.input.content.push(Content::Image {
        media_type: "image/png".into(),
        data: vec![0, 11, 255].into(),
    });
    let original = turns::submit(&mut db, &input).unwrap();
    assert_eq!(turns::submit(&mut db, &input).unwrap(), original);
    assert_eq!(turns::get_item(&db, input.item_id).unwrap(), original);
    assert!(
        matches!(&original.body, ItemBody::Message {content,..} if matches!(content.as_slice(), [MessageContent::Text { text },MessageContent::Image {data,..}] if text == "original" && data.as_ref() == [0,11,255]))
    );
    let mut changed = request(session.selected_branch_id, InputMode::Followup, "changed");
    changed.item_id = input.item_id;
    changed.turn_id = input.turn_id;
    assert!(turns::submit(&mut db, &changed).is_err());
    assert_eq!(
        turns::withdraw(&mut db, input.item_id, "2026-01-01T00:00:02Z").unwrap(),
        original
    );
    assert!(
        matches!(turns::get_turn(&db, input.turn_id).unwrap().state, TurnState::Withdrawn {first_item,..} if first_item == input.item_id)
    );
    assert_eq!(turns::submit(&mut db, &input).unwrap(), original);
    assert!(turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Resume,
        "2026-01-01T00:00:03Z"
    )
    .unwrap()
    .is_none());
    assert!(turns::pending(&db, session.selected_branch_id)
        .unwrap()
        .is_empty());
}

#[test]
fn queued_permission_skips_inject_and_resume_prefers_startable_inputs() {
    let (mut db, session) = database();
    let branch = session.selected_branch_id;
    let inject = request(branch, InputMode::Inject, "inject first");
    turns::submit(&mut db, &inject).unwrap();
    assert!(
        turns::admit(&mut db, branch, Admission::Queued, "2026-01-01T00:00:02Z")
            .unwrap()
            .is_none()
    );
    let follow = request(branch, InputMode::Followup, "followup");
    turns::submit(&mut db, &follow).unwrap();
    let admitted = turns::admit(&mut db, branch, Admission::Resume, "2026-01-01T00:00:03Z")
        .unwrap()
        .unwrap();
    assert_eq!(admitted.id, follow.turn_id);
    assert!(matches!(
        admitted.state,
        TurnState::Running {
            parent: None,
            consumed_through: None,
            ..
        }
    ));
    assert_eq!(
        turns::items(&db, admitted.id).unwrap()[0].id,
        follow.item_id
    );
    assert!(turns::admit(&mut db, branch, Admission::Resume, "2026-01-01T00:00:04Z").is_err());
    turns::finish(
        &mut db,
        admitted.id,
        TurnResult::Yielded,
        Usage::default(),
        "2026-01-01T00:00:05Z",
    )
    .unwrap();
    let resumed = turns::admit(&mut db, branch, Admission::Resume, "2026-01-01T00:00:06Z")
        .unwrap()
        .unwrap();
    assert_eq!(resumed.id, inject.turn_id);
    assert!(
        matches!(resumed.state, TurnState::Running {parent:Some(TurnCursor::EndOfTurn {turn_id}),..} if turn_id == follow.turn_id)
    );
}

#[test]
fn fifo_queue_does_not_start_followups_while_a_turn_is_running() {
    let (mut db, session) = database();
    let branch = session.selected_branch_id;
    let first = request(branch, InputMode::Steer, "first");
    let second = request(branch, InputMode::Followup, "second");
    let third = request(branch, InputMode::Followup, "third");
    for input in [&first, &second, &third] {
        turns::submit(&mut db, input).unwrap();
    }
    let run = turns::admit(&mut db, branch, Admission::Queued, "2026-01-01T00:00:02Z")
        .unwrap()
        .unwrap();
    assert_eq!(run.id, first.turn_id);
    assert_eq!(
        turns::pending(&db, branch)
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        vec![second.turn_id, third.turn_id]
    );
    assert!(turns::admit(&mut db, branch, Admission::Queued, "2026-01-01T00:00:03Z").is_err());
    turns::finish(
        &mut db,
        run.id,
        TurnResult::Yielded,
        Usage::default(),
        "2026-01-01T00:00:04Z",
    )
    .unwrap();
    assert_eq!(
        turns::admit(&mut db, branch, Admission::Queued, "2026-01-01T00:00:05Z")
            .unwrap()
            .unwrap()
            .id,
        second.turn_id
    );
}

#[test]
fn confirmation_atomically_moves_original_input_and_advances_checkpoint() {
    let (mut db, session) = database();
    let branch = session.selected_branch_id;
    let first = request(branch, InputMode::Followup, "first");
    let steer = request(branch, InputMode::Steer, "steer");
    let follow = request(branch, InputMode::Followup, "later");
    for input in [&first, &steer, &follow] {
        turns::submit(&mut db, input).unwrap();
    }
    let original = turns::get_item(&db, steer.item_id).unwrap();
    let running = turns::admit(&mut db, branch, Admission::Queued, "2026-01-01T00:00:02Z")
        .unwrap()
        .unwrap();
    let response = output(&session, running.id, 2);
    let mut batch = Confirmation {
        expected_next_position: 1,
        items: vec![response.clone()],
        consume: vec![steer.item_id],
        accept_initial: false,
        usage: usage(),
    };
    assert!(turns::confirm(&mut db, running.id, &batch).is_err());
    assert_eq!(turns::get_item(&db, steer.item_id).unwrap(), original);
    assert_eq!(turns::items(&db, running.id).unwrap().len(), 1);
    assert!(
        matches!(turns::get_turn(&db, running.id).unwrap().state, TurnState::Running {consumed_through:None,usage,..} if usage == Usage::default())
    );
    batch.accept_initial = true;
    let confirmed = turns::confirm(&mut db, running.id, &batch).unwrap();
    assert!(
        matches!(confirmed.state, TurnState::Running {consumed_through:Some(id),usage:actual,..} if id == steer.item_id && actual == usage())
    );
    let mut moved = original.clone();
    moved.turn_id = running.id;
    moved.position = 1;
    assert_eq!(turns::get_item(&db, steer.item_id).unwrap(), moved);
    assert!(turns::get_turn(&db, steer.turn_id).is_err());
    assert_eq!(
        turns::items(&db, running.id).unwrap(),
        vec![
            turns::get_item(&db, first.item_id).unwrap(),
            moved.clone(),
            response
        ]
    );
    assert_eq!(turns::submit(&mut db, &steer).unwrap(), moved);
    assert_eq!(
        turns::pending(&db, branch)
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        vec![follow.turn_id]
    );
    assert!(turns::confirm(&mut db, running.id, &batch).is_err());
}

#[test]
fn stale_or_invalid_batch_cannot_partially_consume_input_or_change_usage() {
    let (mut db, session) = database();
    let branch = session.selected_branch_id;
    let first = request(branch, InputMode::Followup, "first");
    let steer = request(branch, InputMode::Steer, "steer");
    turns::submit(&mut db, &first).unwrap();
    let original = turns::submit(&mut db, &steer).unwrap();
    let run = turns::admit(&mut db, branch, Admission::Queued, "2026-01-01T00:00:02Z")
        .unwrap()
        .unwrap();
    let batch = Confirmation {
        expected_next_position: 1,
        consume: vec![steer.item_id],
        accept_initial: true,
        items: vec![output(&session, run.id, 9)],
        usage: usage(),
    };
    assert!(turns::confirm(&mut db, run.id, &batch).is_err());
    assert_eq!(turns::get_item(&db, steer.item_id).unwrap(), original);
    assert!(
        matches!(turns::get_turn(&db, steer.turn_id).unwrap().state, TurnState::Pending {first_item} if first_item==steer.item_id)
    );
    assert_eq!(turns::get_turn(&db, run.id).unwrap(), run);
    assert_eq!(turns::items(&db, run.id).unwrap().len(), 1);
    let stale = Confirmation {
        expected_next_position: 0,
        items: vec![],
        consume: vec![],
        accept_initial: true,
        usage: usage(),
    };
    assert!(turns::confirm(&mut db, run.id, &stale).is_err());
    assert_eq!(turns::get_turn(&db, run.id).unwrap(), run);
}

#[test]
fn explicit_file_reopen_keeps_running_pending_and_withdrawn_facts_without_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("target.sqlite");
    let (project, session) = facts();
    let (running, pending, withdrawn) = {
        let mut db = Connection::open(&path).unwrap();
        turns::initialize(&mut db, &project, &session).unwrap();
        let first = request(session.selected_branch_id, InputMode::Followup, "first");
        let pending = request(session.selected_branch_id, InputMode::Inject, "pending");
        let withdrawn = request(session.selected_branch_id, InputMode::Followup, "withdrawn");
        for input in [&first, &pending, &withdrawn] {
            turns::submit(&mut db, input).unwrap();
        }
        let running = turns::admit(
            &mut db,
            session.selected_branch_id,
            Admission::Queued,
            "2026-01-01T00:00:02Z",
        )
        .unwrap()
        .unwrap();
        turns::withdraw(&mut db, withdrawn.item_id, "2026-01-01T00:00:03Z").unwrap();
        (running, pending, withdrawn)
    };
    let db = Connection::open(&path).unwrap();
    assert_eq!(turns::get_turn(&db, running.id).unwrap(), running);
    assert!(
        matches!(turns::get_turn(&db, pending.turn_id).unwrap().state, TurnState::Pending {first_item} if first_item==pending.item_id)
    );
    assert!(
        matches!(turns::get_turn(&db, withdrawn.turn_id).unwrap().state, TurnState::Withdrawn {first_item,..} if first_item==withdrawn.item_id)
    );
    assert_eq!(
        turns::pending(&db, session.selected_branch_id)
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        vec![pending.turn_id]
    );
}

#[test]
fn regression_archiving_does_not_block_confirmation_or_finishing_a_running_turn() {
    for table in ["sessions", "projects"] {
        let (mut db, session) = database();
        let first = request(session.selected_branch_id, InputMode::Followup, "first");
        turns::submit(&mut db, &first).unwrap();
        let running = turns::admit(
            &mut db,
            session.selected_branch_id,
            Admission::Queued,
            "2026-01-01T00:00:02Z",
        )
        .unwrap()
        .unwrap();
        let id = if table == "sessions" {
            session.id.to_string()
        } else {
            session.project_id.to_string()
        };
        db.execute(&format!("UPDATE {table} SET archived=1 WHERE id=?1"), [id])
            .unwrap();
        let batch = Confirmation {
            expected_next_position: 1,
            items: vec![output(&session, running.id, 1)],
            consume: vec![],
            accept_initial: true,
            usage: usage(),
        };
        turns::confirm(&mut db, running.id, &batch)
            .unwrap_or_else(|e| panic!("{table} archive blocked confirmation: {e}"));
        let finished = turns::finish(
            &mut db,
            running.id,
            TurnResult::Cancelled,
            usage(),
            "2026-01-01T00:00:03Z",
        )
        .unwrap();
        assert!(matches!(
            finished.state,
            TurnState::Finished {
                result: TurnResult::Cancelled,
                ..
            }
        ));
        let new = request(session.selected_branch_id, InputMode::Followup, "new");
        assert!(turns::submit(&mut db, &new).is_err());
        assert!(turns::admit(
            &mut db,
            session.selected_branch_id,
            Admission::Queued,
            "2026-01-01T00:00:04Z"
        )
        .is_err());
    }
}

#[test]
fn regression_notification_sources_only_accept_their_valid_input_modes() {
    use ash_core::{ItemRef, Reference, TurnRef};
    let (mut db, session) = database();
    let first = request(session.selected_branch_id, InputMode::Followup, "first");
    turns::submit(&mut db, &first).unwrap();
    let running = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    turns::finish(
        &mut db,
        running.id,
        TurnResult::Yielded,
        Usage::default(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    let cancelled = MessageSource::RequestCancelled {
        request: Reference::Item {
            target: ItemRef {
                session_id: session.id,
                item_id: first.item_id,
                content_index: None,
            },
        },
    };
    let finished = MessageSource::AgentFinished {
        execution: TurnRef {
            session_id: session.id,
            turn_id: running.id,
        },
        result: TurnResult::Yielded,
    };
    for (source, mode, valid) in [
        (cancelled.clone(), InputMode::Followup, false),
        (cancelled.clone(), InputMode::Steer, false),
        (cancelled, InputMode::Inject, true),
        (finished.clone(), InputMode::Steer, false),
        (finished.clone(), InputMode::Followup, true),
        (finished, InputMode::Inject, true),
    ] {
        let mut input = request(session.selected_branch_id, mode, "notification");
        input.source = source;
        let count = turns::pending(&db, session.selected_branch_id)
            .unwrap()
            .len();
        let result = turns::submit(&mut db, &input);
        assert_eq!(
            result.is_ok(),
            valid,
            "mode {mode:?} unexpected result {result:?}"
        );
        assert_eq!(
            turns::pending(&db, session.selected_branch_id)
                .unwrap()
                .len(),
            count + usize::from(valid)
        );
    }
}

#[test]
fn regression_non_user_inputs_cannot_be_withdrawn() {
    let (mut db, session) = database();
    for source in [
        MessageSource::Goal { revision: 1 },
        MessageSource::Channel {
            channel_id: "channel".into(),
            sender: "sender".into(),
        },
    ] {
        let mut input = request(session.selected_branch_id, InputMode::Followup, "input");
        input.source = source;
        let original = turns::submit(&mut db, &input).unwrap();
        assert!(turns::withdraw(&mut db, input.item_id, "2026-01-01T00:00:02Z").is_err());
        assert_eq!(turns::get_item(&db, input.item_id).unwrap(), original);
        assert!(
            matches!(turns::get_turn(&db, input.turn_id).unwrap().state, TurnState::Pending {first_item} if first_item == input.item_id)
        );
    }
}

#[test]
fn fork_shares_only_confirmed_prefix_and_preserves_original_execution() {
    let (mut db, session) = database();
    let input = request(session.selected_branch_id, InputMode::Followup, "input");
    turns::submit(&mut db, &input).unwrap();
    let run = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    let first = output(&session, run.id, 1);
    let second = output(&session, run.id, 2);
    turns::confirm(
        &mut db,
        run.id,
        &Confirmation {
            expected_next_position: 1,
            items: vec![first.clone(), second.clone()],
            consume: vec![],
            accept_initial: true,
            usage: usage(),
        },
    )
    .unwrap();
    let finished = turns::finish(
        &mut db,
        run.id,
        TurnResult::Yielded,
        usage(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    let id = BranchId::new();
    let cursor = TurnCursor::ThroughItem {
        turn_id: run.id,
        item_id: first.id,
    };
    let request = serde_json::json!({"kind":"fork"});
    let branch = turns::fork(&mut db, session.id, id, Some(cursor), request.clone()).unwrap();
    let history = turns::history(&db, &branch, None).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].0, finished);
    assert_eq!(
        history[0].1.iter().map(|item| item.id).collect::<Vec<_>>(),
        vec![input.item_id, first.id]
    );
    assert_eq!(turns::items(&db, run.id).unwrap().len(), 3);
    assert_eq!(
        turns::fork(&mut db, session.id, id, Some(cursor), request).unwrap(),
        branch
    );
    assert!(turns::fork(
        &mut db,
        session.id,
        BranchId::new(),
        Some(TurnCursor::EndOfTurn { turn_id: run.id }),
        serde_json::json!({"kind":"fork"})
    )
    .is_err());
}

#[test]
fn interrupted_recovery_preserves_confirmed_usage_and_never_requeues_input() {
    let (mut db, session) = database();
    let input = request(session.selected_branch_id, InputMode::Followup, "input");
    turns::submit(&mut db, &input).unwrap();
    let run = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    turns::confirm(
        &mut db,
        run.id,
        &Confirmation {
            expected_next_position: 1,
            items: vec![output(&session, run.id, 1)],
            consume: vec![],
            accept_initial: true,
            usage: usage(),
        },
    )
    .unwrap();
    assert_eq!(turns::recover(&mut db, "2026-01-01T00:00:03Z").unwrap(), 1);
    let recovered = turns::get_turn(&db, run.id).unwrap();
    assert!(
        matches!(recovered.state,TurnState::Finished { result:TurnResult::Interrupted, usage:actual, consumed_through:Some(id),.. } if actual==usage() && id==input.item_id)
    );
    assert_eq!(turns::items(&db, run.id).unwrap().len(), 2);
    assert!(turns::pending(&db, session.selected_branch_id)
        .unwrap()
        .is_empty());
    assert_eq!(turns::recover(&mut db, "2026-01-01T00:00:04Z").unwrap(), 0);
}

#[test]
fn promoted_followup_requires_exact_runtime_authorization_without_changing_submission() {
    let (mut db, session) = database();
    let first = request(session.selected_branch_id, InputMode::Followup, "first");
    let promoted = request(session.selected_branch_id, InputMode::Followup, "promoted");
    turns::submit(&mut db, &first).unwrap();
    let original = turns::submit(&mut db, &promoted).unwrap();
    let run = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    let batch = Confirmation {
        expected_next_position: 1,
        items: vec![],
        consume: vec![promoted.item_id],
        accept_initial: true,
        usage: Usage::default(),
    };
    assert!(turns::confirm(&mut db, run.id, &batch).is_err());
    assert_eq!(turns::get_item(&db, promoted.item_id).unwrap(), original);
    turns::confirm_promoted(
        &mut db,
        run.id,
        &batch,
        &[promoted.item_id].into_iter().collect(),
    )
    .unwrap();
    let moved = turns::get_item(&db, promoted.item_id).unwrap();
    assert_eq!(moved.turn_id, run.id);
    assert_eq!(moved.body, original.body);
    assert!(turns::get_turn(&db, promoted.turn_id).is_err());
}

#[test]
fn deleting_session_cascades_items_and_blobs_but_direct_delete_is_rejected() {
    let (mut db, session) = database();
    let mut input = request(session.selected_branch_id, InputMode::Followup, "image");
    input.input.content.push(Content::Image {
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
    });
    turns::submit(&mut db, &input).unwrap();
    assert!(db
        .execute("DELETE FROM items WHERE id=?1", [input.item_id.to_string()])
        .is_err());
    assert!(db
        .execute(
            "DELETE FROM item_images WHERE item_id=?1",
            [input.item_id.to_string()]
        )
        .is_err());
    let tx = db.transaction().unwrap();
    tx.execute_batch("PRAGMA defer_foreign_keys=ON").unwrap();
    tx.execute("DELETE FROM sessions WHERE id=?1", [session.id.to_string()])
        .unwrap();
    tx.commit().unwrap();
    for table in ["sessions", "branches", "turns", "items", "item_images"] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

#[test]
fn edit_returns_original_draft_without_enqueuing_or_changing_history() {
    let (mut db, session) = database();
    let first = request(session.selected_branch_id, InputMode::Followup, "original");
    turns::submit(&mut db, &first).unwrap();
    let run = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    turns::confirm(
        &mut db,
        run.id,
        &Confirmation {
            expected_next_position: 1,
            items: vec![output(&session, run.id, 1)],
            consume: vec![],
            accept_initial: true,
            usage: usage(),
        },
    )
    .unwrap();
    turns::finish(
        &mut db,
        run.id,
        TurnResult::Yielded,
        usage(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    let branch_id = BranchId::new();
    let (branch, draft) = turns::edit(&mut db, first.item_id, branch_id).unwrap();
    assert_eq!(draft, first.input);
    assert!(branch.head.is_none());
    assert!(turns::pending(&db, branch_id).unwrap().is_empty());
    assert_eq!(turns::get_item(&db, first.item_id).unwrap().turn_id, run.id);
    let (replayed, again) = turns::edit(&mut db, first.item_id, branch_id).unwrap();
    assert_eq!(replayed, branch);
    assert_eq!(again, draft);
}

#[test]
fn regeneration_creates_new_branch_and_pending_input_without_copying_prior_history() {
    let (mut db, session) = database();
    let original = request(session.selected_branch_id, InputMode::Followup, "original");
    turns::submit(&mut db, &original).unwrap();
    let run = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    turns::finish(
        &mut db,
        run.id,
        TurnResult::Yielded,
        Usage::default(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    let new_branch = BranchId::new();
    let new_item = ItemId::new();
    let new_turn = TurnId::new();
    let (branch, item) = turns::regenerate(
        &mut db,
        original.item_id,
        new_branch,
        new_item,
        new_turn,
        "2026-01-01T00:00:04Z",
    )
    .unwrap();
    assert!(branch.head.is_none());
    assert_eq!(item.id, new_item);
    assert_eq!(item.turn_id, new_turn);
    assert_eq!(
        turns::get_item(&db, original.item_id).unwrap().turn_id,
        run.id
    );
    assert!(
        matches!(turns::get_turn(&db,new_turn).unwrap().state,TurnState::Pending {first_item} if first_item==new_item)
    );
    assert_eq!(
        turns::regenerate(
            &mut db,
            original.item_id,
            new_branch,
            new_item,
            new_turn,
            "2026-01-01T00:00:04Z"
        )
        .unwrap(),
        (branch, item)
    );
}

#[test]
fn copy_in_remaps_all_owned_identities_and_clears_provider_without_copying_grants() {
    let (mut db, source) = database();
    let input = request(source.selected_branch_id, InputMode::Followup, "source");
    turns::submit(&mut db, &input).unwrap();
    let run = turns::admit(
        &mut db,
        source.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    let mut response = output(&source, run.id, 1);
    let ItemBody::Message { reply_to, .. } = &mut response.body else {
        panic!("expected an assistant message");
    };
    *reply_to = Some(ash_core::Reference::Item {
        target: ash_core::ItemRef {
            session_id: source.id,
            item_id: input.item_id,
            content_index: Some(0),
        },
    });
    response.provider = Some(ash_core::ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "private".into(),
        model: "model".into(),
        data: serde_json::json!({"signature":"secret"}),
    });
    turns::confirm(
        &mut db,
        run.id,
        &Confirmation {
            expected_next_position: 1,
            items: vec![response.clone()],
            consume: vec![],
            accept_initial: true,
            usage: usage(),
        },
    )
    .unwrap();
    turns::finish(
        &mut db,
        run.id,
        TurnResult::Yielded,
        usage(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    let mut dest = source.clone();
    dest.id = SessionId::new();
    dest.root_id = dest.id;
    dest.selected_branch_id = BranchId::new();
    let tx = db.transaction().unwrap();
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;").unwrap();
    tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,title,config,archived,revision,origin,created_at,updated_at) SELECT ?1,project_id,NULL,?1,?2,name,title,config,archived,revision,origin,created_at,updated_at FROM sessions WHERE id=?3",rusqlite::params![dest.id.to_string(),dest.selected_branch_id.to_string(),source.id.to_string()]).unwrap();
    let selected = turns::copy_in(&tx, source.id, source.selected_branch_id, &dest).unwrap();
    tx.commit().unwrap();
    assert_ne!(selected, source.selected_branch_id);
    let branch = turns::get_branch(&db, selected).unwrap();
    let history = turns::history(&db, &branch, None).unwrap();
    let [(copied, items)] = history.as_slice() else {
        panic!("expected one copied Turn");
    };
    assert_eq!(copied.session_id, dest.id);
    assert_ne!(copied.id, run.id);
    let [copied_input, copied_output] = items.as_slice() else {
        panic!("expected the copied input and output");
    };
    assert_ne!(copied_input.id, input.item_id);
    assert_ne!(copied_output.id, response.id);
    assert!(copied_output.provider.is_none());
    let ItemBody::Message { reply_to, .. } = &mut response.body else {
        panic!("expected an assistant message");
    };
    *reply_to = Some(ash_core::Reference::Item {
        target: ash_core::ItemRef {
            session_id: dest.id,
            item_id: copied_input.id,
            content_index: Some(0),
        },
    });
    assert_eq!(copied_output.body, response.body);
    assert_eq!(
        turns::get_item(&db, response.id).unwrap().provider,
        response.provider
    );
    assert!(
        matches!(copied.state,TurnState::Finished {usage:actual,consumed_through:Some(id),..} if actual==usage() && id==copied_input.id)
    );
}

#[test]
fn caller_owned_transaction_rolls_back_composed_submit_admit_and_confirmation() {
    let (mut db, session) = database();
    let input = request(session.selected_branch_id, InputMode::Followup, "composed");
    let tx = db.transaction().unwrap();
    turns::submit_in(&tx, &input).unwrap();
    let running = turns::admit_in(
        &tx,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    let batch = Confirmation {
        expected_next_position: 1,
        items: vec![output(&session, running.id, 1)],
        consume: vec![],
        accept_initial: true,
        usage: usage(),
    };
    turns::confirm_in(&tx, running.id, &batch, &Default::default()).unwrap();
    turns::finish_in(
        &tx,
        running.id,
        TurnResult::Yielded,
        usage(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    tx.rollback().unwrap();
    assert!(turns::get_turn(&db, input.turn_id).is_err());
    assert!(turns::get_item(&db, input.item_id).is_err());
    assert!(turns::pending(&db, session.selected_branch_id)
        .unwrap()
        .is_empty());
}

#[test]
fn empty_failed_compaction_is_a_real_turn_and_a_valid_fixed_parent() {
    let (mut db, session) = database();
    let id = TurnId::new();
    let turn = turns::compact(
        &mut db,
        session.selected_branch_id,
        id,
        "2026-01-01T00:00:01Z",
        Some(session.revision),
    )
    .unwrap();
    assert!(matches!(
        turn.state,
        TurnState::Running {
            execution: ash_core::TurnKind::Compaction,
            ..
        }
    ));
    assert!(turns::items(&db, id).unwrap().is_empty());
    turns::finish(
        &mut db,
        id,
        TurnResult::Failed("before any item".into()),
        Usage::default(),
        "2026-01-01T00:00:02Z",
    )
    .unwrap();
    let next = request(session.selected_branch_id, InputMode::Followup, "next");
    turns::submit(&mut db, &next).unwrap();
    let next_turn = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:03Z",
    )
    .unwrap()
    .unwrap();
    assert!(
        matches!(next_turn.state,TurnState::Running {parent:Some(TurnCursor::EndOfTurn {turn_id}),..} if turn_id==id)
    );
}

#[test]
fn submission_header_conflict_is_reported_before_loading_missing_image_bytes() {
    let (mut db, session) = database();
    let mut request = request(session.selected_branch_id, InputMode::Followup, "image");
    request.input.content.push(Content::Image {
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
    });
    turns::submit(&mut db, &request).unwrap();
    // Simulate storage corruption only in this in-memory fixture.
    db.execute_batch("DROP TRIGGER item_images_retain;")
        .unwrap();
    db.execute(
        "DELETE FROM item_images WHERE item_id=?1",
        [request.item_id.to_string()],
    )
    .unwrap();
    let mut changed = request.clone();
    changed.mode = InputMode::Steer;
    assert!(matches!(
        turns::submit(&mut db, &changed),
        Err(ash_core::AshError::App(ash_core::AppError::Conflict))
    ));
    assert!(matches!(
        turns::submit(&mut db, &request),
        Err(ash_core::AshError::Storage(_))
    ));
}

#[test]
fn terminal_notifications_allow_empty_text_but_ordinary_inputs_and_invalid_images_do_not() {
    use ash_core::{ItemRef, Reference, TurnRef};
    let (mut db, session) = database();
    let empty = request(session.selected_branch_id, InputMode::Followup, "");
    assert!(turns::submit(&mut db, &empty).is_err());
    let first = request(session.selected_branch_id, InputMode::Followup, "first");
    turns::submit(&mut db, &first).unwrap();
    let turn = turns::admit(
        &mut db,
        session.selected_branch_id,
        Admission::Queued,
        "2026-01-01T00:00:02Z",
    )
    .unwrap()
    .unwrap();
    turns::finish(
        &mut db,
        turn.id,
        TurnResult::Cancelled,
        Usage::default(),
        "2026-01-01T00:00:03Z",
    )
    .unwrap();
    let cancelled = MessageSource::RequestCancelled {
        request: Reference::Item {
            target: ItemRef {
                session_id: session.id,
                item_id: first.item_id,
                content_index: None,
            },
        },
    };
    let finished = MessageSource::AgentFinished {
        execution: TurnRef {
            session_id: session.id,
            turn_id: turn.id,
        },
        result: TurnResult::Cancelled,
    };
    for (source, mode) in [
        (cancelled, InputMode::Inject),
        (finished, InputMode::Followup),
    ] {
        let mut input = request(session.selected_branch_id, mode, "");
        input.source = source.clone();
        let item = turns::submit(&mut db, &input).unwrap();
        assert!(matches!(item.body, ItemBody::Message {source: actual,..} if actual == source));
        let mut invalid = request(session.selected_branch_id, mode, "");
        invalid.source = source;
        invalid.input.content.push(Content::Image {
            media_type: "image/png".into(),
            data: Vec::<u8>::new().into(),
        });
        assert!(turns::submit(&mut db, &invalid).is_err());
    }
}
