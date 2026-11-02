use super::*;
use ash_core::{AshError, Content, ProviderData, ToolCallId, ToolOutput, ToolProgress};
use serde_json::json;
use std::time::Instant;

const TIME: &str = "2026-10-19T00:00:00.000000000Z";
fn history_page(
    c: &Connection,
    session: SessionId,
    branch: BranchId,
    position: crate::HistoryPosition,
) -> Result<crate::HistoryPage> {
    super::history_page(c, session, branch, position, crate::HistoryLimit::default())
}
fn fixture() -> (Connection, Branch) {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;
        CREATE TABLE sessions(id TEXT PRIMARY KEY,parent_id TEXT,selected_branch_id TEXT NOT NULL,revision INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL DEFAULT '2026-10-19T00:00:00.000000000Z',
            FOREIGN KEY(selected_branch_id,id) REFERENCES branches(id,session_id) DEFERRABLE INITIALLY DEFERRED);").unwrap();
    c.execute_batch(SCHEMA).unwrap();
    let root = Branch::root(BranchId::new(), SessionId::new());
    c.execute_batch("BEGIN").unwrap();
    c.execute(
        "INSERT INTO sessions(id,selected_branch_id) VALUES(?1,?2)",
        params![root.session_id.to_string(), root.id.to_string()],
    )
    .unwrap();
    create_root(&c, &root).unwrap();
    c.execute_batch("COMMIT").unwrap();
    (c, root)
}
fn revision(c: &Connection, session: SessionId) -> u64 {
    selected(c, session).unwrap().1
}
fn submit(c: &mut Connection, branch: BranchId, text: &str) -> Message {
    let result = enqueue(
        c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: branch,
            input: Input::user(text),
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap();
    assert!(result.inserted);
    result.message
}
fn claim(c: &mut Connection, branch: BranchId) -> (Message, Message) {
    claim_head(c, branch, MessageId::new(), TIME.into())
        .unwrap()
        .unwrap()
}
fn complete(c: &mut Connection, branch: BranchId, text: &str) -> (Message, Message) {
    submit(c, branch, "question");
    let (input, assistant) = claim(c, branch);
    confirm(
        c,
        assistant.id,
        vec![Part::text(text)],
        Usage::default(),
        &[],
    )
    .unwrap();
    let assistant = finish(
        c,
        assistant.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    (input, assistant)
}
fn count(c: &Connection, table: &str) -> i64 {
    c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}
fn fork_at(c: &mut Connection, session: SessionId, after: Option<MessageId>) -> Branch {
    let rev = revision(c, session);
    fork(c, session, BranchId::new(), after, rev).unwrap()
}
fn tool() -> Part {
    Part::new(PartBody::Tool {
        preview: Default::default(),
        call_id: ToolCallId::new(),
        name: "send_message".into(),
        progress: ToolProgress::Finished {
            input: json!({}),
            result: Ok(ToolOutput::from("received")),
        },
    })
}

#[test]
fn public_history_excludes_arguments_results_images_and_provider_data() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, assistant) = claim(&mut c, root.id);
    let mut part = tool();
    if let PartBody::Tool {
        progress: ToolProgress::Finished { input, .. },
        preview,
        ..
    } = &mut part.body
    {
        *input = json!({"private":"unrequested argument".repeat(100_000)});
        **preview = ash_core::ToolPreview::text("small preview");
    }
    confirm(
        &mut c,
        assistant.id,
        vec![part.clone()],
        Usage::default(),
        &[],
    )
    .unwrap();
    let (payload, result): (String, String) = c
        .query_row(
            "SELECT payload,result_payload FROM message_parts WHERE id=?1",
            [part.id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(!payload.contains("received"));
    assert!(!payload.contains("unrequested argument"));
    assert!(payload.len() < 1024);
    assert_eq!(
        tool_input(&c, root.session_id, assistant.id, part.id).unwrap()["private"],
        "unrequested argument".repeat(100_000)
    );
    assert!(result.contains("received"));
    assert_eq!(message(&c, assistant.id).unwrap().parts, vec![part.clone()]);
    // A public query must not deserialize either private column.
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET result_payload='broken',input_payload='broken',provider='broken' WHERE id=?1",
        [part.id.to_string()],
    )
    .unwrap();
    let page = history_page(&c, root.session_id, root.id, crate::HistoryPosition::Latest).unwrap();
    let json = serde_json::to_string(&page).unwrap();
    assert!(!json.contains("received"));
    assert!(!json.contains("broken"));
    assert!(page.messages.last().unwrap().parts.is_empty());
    assert_eq!(page.messages.last().unwrap().overview.tool_count, 1);
    let process = process_page(
        &c,
        root.session_id,
        assistant.id,
        crate::ProcessPosition::Latest,
        &[],
    )
    .unwrap();
    assert!(matches!(
        process.parts[0].body,
        crate::PartContent::Tool {
            progress: crate::ToolProgressView::Finished {
                result: crate::ToolSummary { success: true, .. },
                ..
            },
            ..
        }
    ));
    assert!(message(&c, assistant.id).is_err());
}

#[test]
fn smaller_history_pages_do_not_read_the_next_message_body() {
    assert!(serde_json::from_str::<crate::HistoryLimit>("0").is_err());
    assert!(serde_json::from_str::<crate::HistoryLimit>("21").is_err());
    let (mut c, root) = fixture();
    for _ in 0..8 {
        complete(&mut c, root.id, "answer");
    }
    let all = history(&c, root.id).unwrap();
    let excluded = all[all.len() - 6].id;
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET payload='broken' WHERE message_id=?1",
        [excluded.to_string()],
    )
    .unwrap();
    let page = super::history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::Latest,
        crate::HistoryLimit::new(5).unwrap(),
    )
    .unwrap();
    assert_eq!(
        page.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        all[all.len() - 5..]
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    );
    assert_eq!(page.before, Some(all[all.len() - 5].id));
    assert!(super::history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::Before {
            message_id: page.before.unwrap()
        },
        crate::HistoryLimit::new(1).unwrap()
    )
    .is_err());
}

#[test]
fn history_pages_cover_adjacent_ancestors_and_restore_an_anchor() {
    let (mut c, root) = fixture();
    for _ in 0..18 {
        complete(&mut c, root.id, "answer");
    }
    let all = history(&c, root.id).unwrap();
    let latest =
        history_page(&c, root.session_id, root.id, crate::HistoryPosition::Latest).unwrap();
    assert_eq!(
        latest.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        all[16..].iter().map(|m| m.id).collect::<Vec<_>>()
    );
    let earlier = history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::Before {
            message_id: latest.before.unwrap(),
        },
    )
    .unwrap();
    assert_eq!(
        earlier.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        all[..16].iter().map(|m| m.id).collect::<Vec<_>>()
    );
    assert!(earlier.before.is_none());
    let anchor = history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::Anchor {
            message_id: all[8].id,
        },
    )
    .unwrap();
    assert_eq!(anchor.messages.last().unwrap().id, all[8].id);
    let gap = history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::After {
            message_id: all[8].id,
        },
    )
    .unwrap();
    assert_eq!(
        gap.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        all[9..29].iter().map(|m| m.id).collect::<Vec<_>>()
    );
    assert_eq!(gap.after, Some(all[28].id));
}

#[test]
fn queue_pages_read_only_the_requested_fifo_range() {
    let (mut c, root) = fixture();
    let inputs = (0..35)
        .map(|_| submit(&mut c, root.id, "queued"))
        .collect::<Vec<_>>();
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET payload='broken' WHERE message_id=?1",
        [inputs[20].id.to_string()],
    )
    .unwrap();
    let first = queue_page(&c, root.session_id, root.id, None).unwrap();
    assert_eq!(
        first.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        inputs[..20].iter().map(|m| m.id).collect::<Vec<_>>()
    );
    assert_eq!(first.next, inputs[19].queue_order());
    assert!(queue_page(&c, root.session_id, root.id, first.next).is_err());
    let tail = queue_page(&c, root.session_id, root.id, inputs[20].queue_order()).unwrap();
    assert_eq!(
        tail.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        inputs[21..].iter().map(|m| m.id).collect::<Vec<_>>()
    );
    assert!(tail.next.is_none());
}

#[test]
fn history_byte_budget_keeps_adjacent_messages_and_reports_an_oversized_anchor() {
    let (mut c, root) = fixture();
    for _ in 0..3 {
        complete(&mut c, root.id, &"x".repeat(7 * 1024 * 1024));
    }
    let all = history(&c, root.id).unwrap();
    let latest =
        history_page(&c, root.session_id, root.id, crate::HistoryPosition::Latest).unwrap();
    assert_eq!(
        latest.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
        all[all.len() - 2..]
            .iter()
            .map(|message| message.id)
            .collect::<Vec<_>>()
    );
    assert!(latest.before.is_some());
    let anchor = all[2].id;
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET payload=json_object('kind','text','text',?1) WHERE message_id=?2",
        params!["x".repeat(crate::MESSAGE_BYTES), anchor.to_string()],
    )
    .unwrap();
    let error = history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::Anchor { message_id: anchor },
    )
    .unwrap_err();
    assert!(
        matches!(error, AshError::App(AppError::MessageTooLarge { message_id }) if message_id == anchor)
    );
}

#[test]
fn history_does_not_read_payloads_outside_the_page() {
    let (mut c, root) = fixture();
    let (_, first) = complete(&mut c, root.id, "old answer");
    for _ in 0..12 {
        complete(&mut c, root.id, "answer");
    }
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET payload='broken' WHERE message_id=?1",
        [first.id.to_string()],
    )
    .unwrap();
    assert_eq!(
        history_page(&c, root.session_id, root.id, crate::HistoryPosition::Latest)
            .unwrap()
            .messages
            .len(),
        20
    );
    assert!(history_page(
        &c,
        root.session_id,
        root.id,
        crate::HistoryPosition::Anchor {
            message_id: first.id
        }
    )
    .is_err());
}

#[test]
fn tool_result_read_checks_all_three_identities() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (input, assistant) = claim(&mut c, root.id);
    let part = tool();
    confirm(
        &mut c,
        assistant.id,
        vec![part.clone()],
        Usage::default(),
        &[],
    )
    .unwrap();
    let crate::ToolResultResponse::Available {
        durability,
        content,
        ..
    } = tool_result(&c, root.session_id, assistant.id, part.id).unwrap()
    else {
        panic!("available result");
    };
    assert_eq!(durability, crate::PartDurability::Confirmed);
    assert_eq!(content.as_ref().as_ref().unwrap().text, "received");
    assert!(matches!(
        tool_result(&c, SessionId::new(), assistant.id, part.id),
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(tool_result(&c, root.session_id, input.id, part.id).is_err());
    assert!(tool_result(&c, root.session_id, assistant.id, PartId::new()).is_err());
    assert_eq!(
        tool_input(&c, root.session_id, assistant.id, part.id).unwrap(),
        json!({})
    );
    assert!(matches!(
        tool_input(&c, SessionId::new(), assistant.id, part.id),
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(tool_input(&c, root.session_id, input.id, part.id).is_err());
    assert!(tool_input(&c, root.session_id, assistant.id, PartId::new()).is_err());
}

#[test]
fn persisted_result_budget_matches_active_metadata_without_counting_image_bytes() {
    for (attachment, allowed) in [
        (
            Content::Image {
                media_type: "image/png".into(),
                data: vec![0; 9 * 1024 * 1024].into(),
            },
            true,
        ),
        (Content::Text("\0".repeat(2 * 1024 * 1024)), false),
    ] {
        let (mut c, root) = fixture();
        submit(&mut c, root.id, "question");
        let (_, assistant) = claim(&mut c, root.id);
        let result = Ok(ToolOutput::with_attachments("small", vec![attachment]));
        let active = crate::tool_result::check_size(&result);
        let part = Part::new(PartBody::Tool {
            preview: Default::default(),
            call_id: ToolCallId::new(),
            name: "fixture".into(),
            progress: ToolProgress::Finished {
                input: json!({}),
                result,
            },
        });
        confirm(
            &mut c,
            assistant.id,
            vec![part.clone()],
            Usage::default(),
            &[],
        )
        .unwrap();
        let persisted = tool_result(&c, root.session_id, assistant.id, part.id);
        assert_eq!(active.is_ok(), allowed);
        assert_eq!(persisted.is_ok(), allowed);
        if allowed {
            assert!(matches!(
                persisted.unwrap(),
                crate::ToolResultResponse::Available { .. }
            ));
        } else {
            assert!(matches!(
                persisted,
                Err(AshError::App(AppError::PayloadTooLarge))
            ));
        }
    }
}

#[test]
fn enqueue_records_activity_only_for_a_new_submission() {
    let (mut c, root) = fixture();
    c.execute(
        "UPDATE sessions SET updated_at='2026-10-18T00:00:00.000000000Z'",
        [],
    )
    .unwrap();
    let input = submit(&mut c, root.id, "question");
    let updated_at = |c: &Connection| {
        c.query_row("SELECT updated_at FROM sessions", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    assert_eq!(updated_at(&c), input.created_at);
    let replay = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: input.id,
            branch_id: root.id,
            input: Input::user("question"),
            origin: ash_core::InputOrigin::User,
            reply_to: None,
            created_at: "2026-10-20T00:00:00.000000000Z".into(),
        },
    )
    .unwrap();
    assert!(!replay.inserted);
    assert_eq!(updated_at(&c), input.created_at);
}

#[test]
fn enqueue_rolls_back_the_message_when_recording_activity_fails() {
    let (mut c, root) = fixture();
    c.execute_batch(
        "CREATE TRIGGER reject_activity BEFORE UPDATE OF updated_at ON sessions
         BEGIN SELECT RAISE(ABORT,'reject activity'); END;",
    )
    .unwrap();
    assert!(enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input::user("question"),
            origin: ash_core::InputOrigin::User,
            reply_to: None,
            created_at: TIME.into(),
        },
    )
    .is_err());
    assert_eq!(count(&c, "messages"), 0);
    assert_eq!(revision(&c, root.session_id), 0);
}

#[test]
fn finish_clamps_activity_to_the_execution_start_when_the_clock_moves_back() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let started_at = "2026-10-20T00:00:00.000000000Z";
    let (_, assistant) = claim_head(&mut c, root.id, MessageId::new(), started_at.into())
        .unwrap()
        .unwrap();
    let finished = finish(
        &mut c,
        assistant.id,
        MessageResult::Yielded,
        "2026-10-19T00:00:00.000000000Z".into(),
        Usage::default(),
    )
    .unwrap();
    let MessageExecution::Finished { finished_at, .. } = finished.execution().unwrap() else {
        panic!("execution must be finished");
    };
    assert_eq!(finished_at, "2026-10-20T00:00:00.000000000Z");
    let updated_at: String = c
        .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(updated_at, finished_at.as_str());
}

#[test]
fn activity_does_not_move_back_when_new_input_is_older_than_recorded_activity() {
    let (mut c, root) = fixture();
    let at = "2026-10-21T00:00:00.000000000Z";
    record_activity(&c, root.session_id, at).unwrap();
    let before = revision(&c, root.session_id);
    submit(&mut c, root.id, "question after clock rollback");
    let updated_at: String = c
        .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(updated_at, at);
    assert_eq!(revision(&c, root.session_id), before + 1);
}

#[test]
fn completion_preserves_activity_from_a_later_queued_input_after_clock_rollback() {
    for recovering in [false, true] {
        let (mut c, root) = fixture();
        submit(&mut c, root.id, "question");
        let (_, assistant) = claim(&mut c, root.id);
        let queued_at = "2026-10-21T00:00:00.000000000Z";
        enqueue(
            &mut c,
            Submission {
                mode: ash_core::InputMode::Active,
                id: MessageId::new(),
                branch_id: root.id,
                input: Input::user("next"),
                origin: ash_core::InputOrigin::User,
                reply_to: None,
                created_at: queued_at.into(),
            },
        )
        .unwrap();
        if recovering {
            assert_eq!(recover(&mut c, TIME).unwrap(), 1);
        } else {
            finish(
                &mut c,
                assistant.id,
                MessageResult::Yielded,
                TIME.into(),
                Usage::default(),
            )
            .unwrap();
        }
        let updated_at: String = c
            .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(updated_at, queued_at, "recovering={recovering}");
    }
}

#[test]
fn recovery_clamps_activity_and_finish_to_the_execution_start() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let started_at = "2026-10-20T00:00:00.000000000Z";
    let (_, assistant) = claim_head(&mut c, root.id, MessageId::new(), started_at.into())
        .unwrap()
        .unwrap();
    let before = revision(&c, root.session_id);
    c.execute_batch(
        "CREATE TRIGGER reject_recovery BEFORE UPDATE OF execution_kind ON messages
         WHEN NEW.execution_kind='finished'
         BEGIN SELECT RAISE(ABORT,'reject recovery'); END;",
    )
    .unwrap();
    assert!(recover(&mut c, TIME).is_err());
    assert!(message(&c, assistant.id).unwrap().result().is_none());
    assert_eq!(revision(&c, root.session_id), before);
    c.execute_batch("DROP TRIGGER reject_recovery").unwrap();
    assert_eq!(recover(&mut c, TIME).unwrap(), 1);
    let restored = message(&c, assistant.id).unwrap();
    let Some(MessageExecution::Finished {
        finished_at,
        result,
        ..
    }) = restored.execution()
    else {
        panic!("recovered execution must be finished");
    };
    assert_eq!(finished_at, started_at);
    assert_eq!(result, &MessageResult::Interrupted);
    let updated_at: String = c
        .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(updated_at, started_at);
    assert_eq!(revision(&c, root.session_id), before + 1);
    assert_eq!(
        recover(&mut c, "2026-10-22T00:00:00.000000000Z").unwrap(),
        0
    );
    assert_eq!(revision(&c, root.session_id), before + 1);
}

#[test]
fn recovery_updates_each_running_session_once_and_leaves_idle_sessions_unchanged() {
    let (mut c, first) = fixture();
    let second = Branch::root(BranchId::new(), SessionId::new());
    let idle = Branch::root(BranchId::new(), SessionId::new());
    let tx = c.transaction().unwrap();
    for root in [&second, &idle] {
        tx.execute(
            "INSERT INTO sessions(id,selected_branch_id) VALUES(?1,?2)",
            params![root.session_id.to_string(), root.id.to_string()],
        )
        .unwrap();
        create_root(&tx, root).unwrap();
    }
    tx.commit().unwrap();
    for (root, started_at) in [
        (&first, "2026-10-20T00:00:00.000000000Z"),
        (&second, "2026-10-22T00:00:00.000000000Z"),
    ] {
        submit(&mut c, root.id, "question");
        claim_head(&mut c, root.id, MessageId::new(), started_at.into())
            .unwrap()
            .unwrap();
    }
    let before = [
        revision(&c, first.session_id),
        revision(&c, second.session_id),
    ];
    let at = "2026-10-21T00:00:00.000000000Z";
    assert_eq!(recover(&mut c, at).unwrap(), 2);
    for (root, updated_at, revision) in [
        (&first, at, before[0] + 1),
        (&second, "2026-10-22T00:00:00.000000000Z", before[1] + 1),
        (&idle, TIME, 0),
    ] {
        let actual: (String, u64) = c
            .query_row(
                "SELECT updated_at,revision FROM sessions WHERE id=?1",
                [root.session_id.to_string()],
                |r| Ok((r.get(0)?, super::super::natural(r, "revision")?)),
            )
            .unwrap();
        assert_eq!(actual, (updated_at.into(), revision));
    }
}

#[test]
fn finish_records_activity_atomically_with_the_execution_result() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, assistant) = claim(&mut c, root.id);
    let before = revision(&c, root.session_id);
    c.execute_batch(
        "CREATE TRIGGER reject_activity BEFORE UPDATE OF updated_at ON sessions
         BEGIN SELECT RAISE(ABORT,'reject activity'); END;",
    )
    .unwrap();
    let at = "2026-10-20T00:00:00.000000000Z";
    assert!(finish(
        &mut c,
        assistant.id,
        MessageResult::Yielded,
        at.into(),
        Usage::default()
    )
    .is_err());
    assert!(message(&c, assistant.id).unwrap().result().is_none());
    assert_eq!(revision(&c, root.session_id), before);
    c.execute_batch("DROP TRIGGER reject_activity").unwrap();
    finish(
        &mut c,
        assistant.id,
        MessageResult::Yielded,
        at.into(),
        Usage::default(),
    )
    .unwrap();
    let updated_at: String = c
        .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(updated_at, at);
}

#[test]
fn fork_shares_prefix_and_keeps_both_suffixes_and_the_original_queue() {
    let (mut c, root) = fixture();
    let (_, shared) = complete(&mut c, root.id, "shared");
    let (_, old) = complete(&mut c, root.id, "old suffix");
    let waiting = submit(&mut c, root.id, "old queued input");
    let before = (count(&c, "messages"), count(&c, "message_parts"));
    let new = fork_at(&mut c, root.session_id, Some(shared.id));
    assert_eq!((count(&c, "messages"), count(&c, "message_parts")), before);
    assert_eq!(history(&c, new.id).unwrap().last().unwrap().id, shared.id);
    assert_eq!(history(&c, root.id).unwrap().last().unwrap().id, old.id);
    assert_eq!(pending(&c, root.id).unwrap()[0].id, waiting.id);
    assert!(pending(&c, new.id).unwrap().is_empty());
    assert!(claim_head(&mut c, root.id, MessageId::new(), TIME.into()).is_err());
    let (new_input, new_output) = complete(&mut c, new.id, "new suffix");
    assert_eq!(new_input.parent_id, Some(shared.id));
    let new_path = history(&c, new.id).unwrap();
    assert_eq!(
        new_path.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![
            shared.parent_id.unwrap(),
            shared.id,
            new_input.id,
            new_output.id
        ]
    );
    let rev = revision(&c, root.session_id);
    select(&mut c, root.session_id, root.id, rev).unwrap();
    let (next, _) = claim(&mut c, root.id);
    assert_eq!(next.id, waiting.id);
    assert_eq!(next.parent_id, Some(old.id));
}

#[test]
fn regeneration_and_editing_fork_before_the_triggering_user_message() {
    let (mut c, root) = fixture();
    let (_, previous) = complete(&mut c, root.id, "previous");
    let (question, old) = complete(&mut c, root.id, "old answer");
    let rev = revision(&c, root.session_id);
    let (retry, submitted) = regenerate(
        &mut c,
        old.id,
        BranchId::new(),
        MessageId::new(),
        rev,
        TIME.into(),
    )
    .unwrap();
    let new_input = submitted.message;
    assert!(submitted.inserted);
    let (claimed, assistant) = claim(&mut c, retry.id);
    assert_eq!(claimed.id, new_input.id);
    assert_ne!(claimed.id, question.id);
    assert_eq!(claimed.parent_id, Some(previous.id));
    finish(
        &mut c,
        assistant.id,
        MessageResult::Cancelled,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let rev = revision(&c, root.session_id);
    let (edit, draft) = edit(&mut c, claimed.id, BranchId::new(), rev).unwrap();
    assert_eq!(draft, question.input_content());
    // Editing returns the draft to the client; the new branch contains no queued copy.
    assert_eq!(
        history(&c, edit.id).unwrap().last().unwrap().id,
        previous.id
    );
    assert!(pending(&c, edit.id).unwrap().is_empty());
    assert_eq!(
        message(&c, old.id).unwrap().result(),
        Some(&MessageResult::Yielded)
    );
    assert_eq!(
        message(&c, question.id).unwrap().input_content(),
        question.input_content()
    );
}

#[test]
fn regeneration_reads_do_not_grow_with_the_original_assistant_body() {
    let rows = |part_count| {
        let (mut c, root) = fixture();
        let input = submit(&mut c, root.id, "question");
        let (_, assistant) = claim(&mut c, root.id);
        confirm(
            &mut c,
            assistant.id,
            (0..part_count).map(|_| Part::text("output")).collect(),
            Usage::default(),
            &[],
        )
        .unwrap();
        finish(
            &mut c,
            assistant.id,
            MessageResult::Yielded,
            TIME.into(),
            Usage::default(),
        )
        .unwrap();
        let rev = revision(&c, root.session_id);
        let ((_, submitted), _, stats) = measure(&mut c, |c| {
            regenerate(
                c,
                assistant.id,
                BranchId::new(),
                MessageId::new(),
                rev,
                TIME.into(),
            )
            .unwrap()
        });
        assert_eq!(submitted.message.input_content(), input.input_content());
        stats.rows
    };
    assert_eq!(rows(1), rows(256));
}

#[test]
fn regeneration_rolls_back_branch_creation_when_input_identity_conflicts() {
    let (mut c, root) = fixture();
    let (input, assistant) = complete(&mut c, root.id, "original");
    let before = selected(&c, root.session_id).unwrap();
    let branches = count(&c, "branches");
    assert!(regenerate(
        &mut c,
        assistant.id,
        BranchId::new(),
        input.id,
        before.1,
        TIME.into()
    )
    .is_err());
    assert_eq!(selected(&c, root.session_id).unwrap(), before);
    assert_eq!(count(&c, "branches"), branches);
}

#[test]
fn regeneration_and_edit_retries_do_not_enqueue_again_or_reselect_the_branch() {
    let (mut c, root) = fixture();
    let (user, assistant) = complete(&mut c, root.id, "original");
    let new_branch = BranchId::new();
    let new_input = MessageId::new();
    let rev = revision(&c, root.session_id);
    let (_, submitted) = regenerate(
        &mut c,
        assistant.id,
        new_branch,
        new_input,
        rev,
        TIME.into(),
    )
    .unwrap();
    assert!(submitted.inserted);
    let later = revision(&c, root.session_id);
    select(&mut c, root.session_id, root.id, later).unwrap();
    let selected_before = selected(&c, root.session_id).unwrap();
    let (_, submitted) = regenerate(
        &mut c,
        assistant.id,
        new_branch,
        new_input,
        rev,
        TIME.into(),
    )
    .unwrap();
    assert!(!submitted.inserted);
    assert_eq!(selected(&c, root.session_id).unwrap(), selected_before);
    assert_eq!(pending(&c, new_branch).unwrap().len(), 1);
    assert!(
        edit(&mut c, user.id, new_branch, selected_before.1).is_err(),
        "request identity cannot be reused by a different action"
    );
    let edit_id = BranchId::new();
    let rev = revision(&c, root.session_id);
    let (_, draft) = edit(&mut c, user.id, edit_id, rev).unwrap();
    assert_eq!(draft, user.input_content());
    let later = revision(&c, root.session_id);
    select(&mut c, root.session_id, root.id, later).unwrap();
    let before = selected(&c, root.session_id).unwrap();
    edit(&mut c, user.id, edit_id, rev).unwrap();
    assert_eq!(selected(&c, root.session_id).unwrap(), before);
    assert!(fork(&mut c, root.session_id, edit_id, user.parent_id, before.1).is_err());
}

#[test]
fn repeated_fork_and_send_do_not_reset_heads_or_move_the_selection() {
    let (mut c, root) = fixture();
    let (_, shared) = complete(&mut c, root.id, "shared");
    let request_id = BranchId::new();
    let expected = revision(&c, root.session_id);
    let new = fork(
        &mut c,
        root.session_id,
        request_id,
        Some(shared.id),
        expected,
    )
    .unwrap();
    let input = submit(&mut c, new.id, "again");
    let (_, assistant) = claim(&mut c, new.id);
    finish(
        &mut c,
        assistant.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let rev = revision(&c, root.session_id);
    select(&mut c, root.session_id, root.id, rev).unwrap();
    let rev = revision(&c, root.session_id);
    let replay = fork(
        &mut c,
        root.session_id,
        request_id,
        Some(shared.id),
        expected,
    )
    .unwrap();
    assert_eq!(replay.head_message_id, Some(assistant.id));
    assert_eq!(selected(&c, root.session_id).unwrap(), (root.id, rev));
    let replay = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: input.id,
            branch_id: new.id,
            input: input.input_content(),
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap();
    assert!(!replay.inserted);
    assert_eq!(
        replay.message.delivery(),
        Some(&Delivery::Claimed { by: assistant.id })
    );
    assert_eq!(selected(&c, root.session_id).unwrap(), (root.id, rev));
    assert!(enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: input.id,
            branch_id: new.id,
            input: Input::user("changed"),
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into()
        }
    )
    .is_err());
    assert!(fork(&mut c, root.session_id, request_id, None, expected).is_err());
}

#[test]
fn stale_revision_sibling_target_and_active_execution_cannot_switch_a_branch() {
    let (mut c, root) = fixture();
    let (_, shared) = complete(&mut c, root.id, "shared");
    let (_, old) = complete(&mut c, root.id, "old");
    let forked = fork_at(&mut c, root.session_id, Some(shared.id));
    let rev = revision(&c, root.session_id);
    assert!(fork(&mut c, root.session_id, BranchId::new(), Some(old.id), rev).is_err());
    assert!(fork(&mut c, root.session_id, BranchId::new(), None, rev - 1).is_err());
    submit(&mut c, forked.id, "running");
    let (_, active) = claim(&mut c, forked.id);
    let rev = revision(&c, root.session_id);
    assert!(matches!(
        fork(&mut c, root.session_id, BranchId::new(), None, rev),
        Err(ash_core::AshError::App(AppError::Busy))
    ));
    assert!(select(&mut c, root.session_id, root.id, rev).is_err());
    finish(
        &mut c,
        active.id,
        MessageResult::Cancelled,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    assert!(fork(&mut c,root.session_id,BranchId::new(),None,rev).is_err(),"join changed the revision; callers must use the revision checked before cancellation at the Runtime boundary");
}

#[test]
fn a_failed_claim_rolls_back_the_input_and_branch_cursor() {
    let (mut c, root) = fixture();
    let (_, old) = complete(&mut c, root.id, "old");
    let waiting = submit(&mut c, root.id, "new");
    let before = selected(&c, root.session_id).unwrap();
    assert!(claim_head(&mut c, root.id, old.id, TIME.into()).is_err());
    assert_eq!(branch(&c, root.id).unwrap().head_message_id, Some(old.id));
    assert_eq!(message(&c, waiting.id).unwrap(), waiting);
    assert_eq!(selected(&c, root.session_id).unwrap(), before);
}

#[test]
fn consumption_cannot_take_agent_input_from_another_branch() {
    let (mut c, root) = fixture();
    let (_, old) = complete(&mut c, root.id, "old");
    let received = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input::user("old delivery"),
            reply_to: None,
            origin: ash_core::InputOrigin::Agent {
                source: old.reference(Some(PartId::new())),
            },
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    let fork = fork_at(&mut c, root.session_id, Some(old.id));
    submit(&mut c, fork.id, "new");
    let (_, active) = claim(&mut c, fork.id);
    let part = tool();
    assert!(confirm(
        &mut c,
        active.id,
        vec![part.clone()],
        Usage::default(),
        &[Consumption {
            input: received.id,
            part: part.id
        }]
    )
    .is_err());
    assert!(message(&c, received.id).unwrap().is_pending());
    assert!(message(&c, active.id).unwrap().parts.is_empty());
}

#[test]
fn deleting_a_session_deletes_all_its_branches_and_shared_parts_once() {
    let (mut c, root) = fixture();
    let (_, shared) = complete(&mut c, root.id, "prefix");
    let fork = fork_at(&mut c, root.session_id, Some(shared.id));
    submit(&mut c, fork.id, "new");
    let (_, active) = claim(&mut c, fork.id);
    confirm(
        &mut c,
        active.id,
        vec![Part::new(PartBody::Summary {
            progress: ash_core::SummaryProgress::Finished {
                text: "summary".into(),
                covered_part: None,
                covered_through: shared.id,
                elapsed_seconds: 0,
            },
        })],
        Usage::default(),
        &[],
    )
    .unwrap();
    finish(
        &mut c,
        active.id,
        MessageResult::Cancelled,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    c.execute(
        "DELETE FROM sessions WHERE id=?1",
        [root.session_id.to_string()],
    )
    .unwrap();
    assert_eq!(count(&c, "branches"), 0);
    assert_eq!(count(&c, "messages"), 0);
    assert_eq!(count(&c, "message_parts"), 0);
    assert_eq!(count(&c, "pragma_foreign_key_check"), 0);
}

#[test]
fn withdrawing_the_queue_head_preserves_later_input_order() {
    let (mut c, root) = fixture();
    let first = submit(&mut c, root.id, "first");
    let second = submit(&mut c, root.id, "second");
    assert_eq!(
        pending(&c, root.id)
            .unwrap()
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        vec![first.id, second.id]
    );
    withdraw(&mut c, first.id, TIME.into()).unwrap();
    assert_eq!(
        message(&c, first.id).unwrap().queue_order(),
        first.queue_order()
    );
    let (input, _) = claim(&mut c, root.id);
    assert_eq!(input.id, second.id);
    assert_eq!(input.queue_order(), second.queue_order());
}

#[test]
fn confirmed_text_reads_only_requested_parts_in_execution_order() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "question");
    let (_, execution) = claim(&mut c, root.id);
    let first = Part::text("first\0text");
    let second = Part::text("second");
    let third = Part::text("unrequested");
    let tool = tool();
    confirm(
        &mut c,
        execution.id,
        vec![first.clone(), tool.clone(), second.clone(), third],
        Usage::default(),
        &[],
    )
    .unwrap();
    // Private fields are deliberately unreadable: printing does not restore them.
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute("UPDATE message_parts SET input_payload='broken',provider='broken',result_payload='broken' WHERE id=?1", [tool.id.to_string()]).unwrap();
    assert_eq!(
        confirmed_text(&c, execution.id, &[second.id, tool.id, first.id, first.id]).unwrap(),
        vec![
            (first.id, "first\0text".into()),
            (second.id, "second".into())
        ]
    );
    assert!(confirmed_text(
        &c,
        input.id,
        &input.parts.iter().map(|p| p.id).collect::<Vec<_>>()
    )
    .unwrap()
    .is_empty());
    assert!(confirmed_text(&c, execution.id, &[]).unwrap().is_empty());
}

#[test]
fn process_pages_bound_payload_reads_and_keep_every_part_in_execution_order() {
    use crate::ProcessPosition;
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "large execution");
    let (_, assistant) = claim(&mut c, root.id);
    let mut parts = vec![Part::new(PartBody::ContextBaseline { values: vec![] })];
    parts.extend((0..999).map(|index| {
        Part::new(PartBody::Reasoning {
            text: format!("step {index}: {}", "hidden body ".repeat(300)),
            elapsed_seconds: 1,
        })
    }));
    parts.push(Part::new(PartBody::Tool {
        call_id: ToolCallId::new(),
        name: "custom".into(),
        preview: Default::default(),
        progress: ToolProgress::Finished {
            input: json!({ "secret": "private input".repeat(100_000) }),
            result: Ok(ToolOutput::from("private output".repeat(100_000))),
        },
    }));
    parts.last_mut().unwrap().provider = Some(ProviderData {
        route: "p/m".into(),
        protocol: "anthropic".into(),
        model: "m".into(),
        data: json!({ "secret": "private provider" }),
        tools_hash: Some("tools".into()),
    });
    let expected: Vec<_> = parts.iter().skip(1).map(|part| part.id).collect();
    confirm(&mut c, assistant.id, parts, Usage::default(), &[]).unwrap();
    let (mut page, _, stats) = measure(&mut c, |c| {
        process_page(
            c,
            root.session_id,
            assistant.id,
            ProcessPosition::Latest,
            &[],
        )
        .unwrap()
    });
    assert_eq!(page.parts.len(), crate::PROCESS_LIMIT);
    assert_eq!(page.parts[0].position, 951);
    assert!(page.range.after.is_none());
    assert!(stats.rows <= 105, "{stats:?}");
    assert_eq!(stats.fullscan_steps, 0, "{stats:?}");
    let json = serde_json::to_string(&page).unwrap();
    assert!(json.len() <= crate::PROCESS_BYTES);
    assert!(!json.contains("private"));
    let (overview, _, overview_stats) = measure(&mut c, |c| {
        public_message(c, root.session_id, assistant.id).unwrap()
    });
    assert!(overview.parts.is_empty());
    assert_eq!(overview.overview.process_count, 1000);
    assert_eq!(overview.overview.tool_count, 1);
    assert!(serde_json::to_vec(&overview).unwrap().len() < 2048);
    assert!(overview_stats.rows <= 4, "{overview_stats:?}");
    assert_eq!(
        overview.overview,
        crate::MessageView::new(&message(&c, assistant.id).unwrap()).overview
    );
    let mut seen: Vec<_> = page.parts.iter().map(|part| part.id).collect();
    while let Some(cursor) = page.range.before.clone() {
        page = process_page(
            &c,
            root.session_id,
            assistant.id,
            ProcessPosition::Before { cursor },
            &[],
        )
        .unwrap();
        assert!(!page.parts.is_empty());
        assert!(page.parts.len() <= crate::PROCESS_LIMIT);
        let mut previous: Vec<_> = page.parts.iter().map(|part| part.id).collect();
        previous.extend(seen);
        seen = previous;
    }
    assert_eq!(seen, expected);
    let cursor = page.range.after.unwrap();
    let next = process_page(
        &c,
        root.session_id,
        assistant.id,
        ProcessPosition::After { cursor },
        &[],
    )
    .unwrap();
    assert_eq!(next.parts[0].id, expected[50]);
}

#[test]
fn process_pages_isolate_a_large_part_and_reject_an_oversized_part_without_an_empty_page() {
    use crate::ProcessPosition;
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "large parts");
    let (_, assistant) = claim(&mut c, root.id);
    let parts = vec![
        Part::text("x".repeat(crate::MESSAGE_BYTES)),
        Part::text("y".repeat(crate::PROCESS_BYTES + 1)),
        Part::text("final"),
    ];
    let large = parts[1].id;
    confirm(&mut c, assistant.id, parts, Usage::default(), &[]).unwrap();
    let overview = public_message(&c, root.session_id, assistant.id).unwrap();
    assert_eq!(
        overview.parts.len(),
        1,
        "hidden bytes cannot reject a lightweight overview"
    );
    let page = process_page(
        &c,
        root.session_id,
        assistant.id,
        ProcessPosition::Latest,
        &[],
    )
    .unwrap();
    assert_eq!(page.parts.len(), 1);
    let page = process_page(
        &c,
        root.session_id,
        assistant.id,
        ProcessPosition::Before {
            cursor: page.range.before.unwrap(),
        },
        &[],
    )
    .unwrap();
    assert_eq!(page.parts.len(), 1);
    assert_eq!(page.parts[0].id, large);
    assert!(matches!(process_page(&c, root.session_id, assistant.id,
        ProcessPosition::Before { cursor: page.range.before.unwrap() }, &[]),
        Err(AshError::App(AppError::MessageTooLarge { message_id })) if message_id == assistant.id));
}

#[test]
fn process_cursors_survive_confirmation_but_reject_revoked_temporary_parts_and_other_messages() {
    use crate::{PartMetadata, ProcessPosition};
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "input");
    let (_, assistant) = claim(&mut c, root.id);
    let part = Part::text("temporary");
    let temporary = [PartMetadata {
        id: part.id,
        position: 0,
        bytes: 256,
    }];
    let page = process_page(
        &c,
        root.session_id,
        assistant.id,
        ProcessPosition::Latest,
        &temporary,
    )
    .unwrap();
    assert!(
        page.parts.is_empty(),
        "the store selects temporary identities without loading their bodies"
    );
    assert_eq!((page.range.start, page.range.end), (0, 1));
    let cursor = crate::ProcessCursor {
        session_id: root.session_id,
        message_id: assistant.id,
        part_id: part.id,
        confirmed_through: None,
    };
    assert!(matches!(
        process_page(
            &c,
            root.session_id,
            assistant.id,
            ProcessPosition::Anchor {
                cursor: cursor.clone()
            },
            &[]
        ),
        Err(AshError::App(AppError::Conflict))
    ));
    confirm(&mut c, assistant.id, vec![part], Usage::default(), &[]).unwrap();
    let page = process_page(
        &c,
        root.session_id,
        assistant.id,
        ProcessPosition::Anchor {
            cursor: cursor.clone(),
        },
        &[],
    )
    .unwrap();
    assert_eq!(page.parts[0].durability, crate::PartDurability::Confirmed);
    let wrong = crate::ProcessCursor {
        message_id: MessageId::new(),
        ..cursor
    };
    assert!(matches!(
        process_page(
            &c,
            root.session_id,
            assistant.id,
            ProcessPosition::Anchor { cursor: wrong },
            &[]
        ),
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        process_page(
            &c,
            SessionId::new(),
            assistant.id,
            ProcessPosition::Latest,
            &[]
        ),
        Err(AshError::App(AppError::Forbidden))
    ));
}

#[test]
fn confirmation_and_consumption_roll_back_together_and_terminal_messages_reject_writes() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "first");
    let (_, active) = claim(&mut c, root.id);
    let source = active.reference(Some(PartId::new()));
    let received = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input::user("agent input"),
            reply_to: None,
            origin: ash_core::InputOrigin::Agent { source },
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    let part = Part::new(PartBody::Received {
        input_ids: vec![received.id],
    });
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 9,
        generation_ms: 11,
    };
    assert!(confirm(
        &mut c,
        active.id,
        vec![part.clone()],
        usage,
        &[Consumption {
            input: received.id,
            part: PartId::new()
        }]
    )
    .is_err());
    assert!(message(&c, active.id).unwrap().parts.is_empty());
    assert!(message(&c, received.id).unwrap().is_pending());
    let confirmed = confirm(
        &mut c,
        active.id,
        vec![part.clone()],
        usage,
        &[Consumption {
            input: received.id,
            part: part.id,
        }],
    )
    .unwrap();
    assert_eq!(confirmed.parts, vec![part.clone()]);
    assert_eq!(confirmed.usage(), usage);
    let consumed = message(&c, received.id).unwrap();
    assert_eq!(
        consumed.delivery(),
        Some(&Delivery::Consumed {
            by: active.reference(Some(part.id))
        })
    );
    assert_eq!(consumed.queue_order(), received.queue_order());
    finish(
        &mut c,
        active.id,
        MessageResult::Cancelled,
        TIME.into(),
        usage,
    )
    .unwrap();
    assert!(confirm(&mut c, active.id, vec![Part::text("late")], usage, &[]).is_err());
    assert!(c
        .execute(
            "UPDATE message_parts SET payload='{}' WHERE id=?1",
            [part.id.to_string()]
        )
        .is_err());
    assert!(c
        .execute(
            "UPDATE messages SET output_tokens=10 WHERE id=?1",
            [active.id.to_string()]
        )
        .is_err());
}

#[test]
fn confirmed_provider_data_and_binary_images_survive_restart_without_replaying_work() {
    let (mut c, root) = fixture();
    let bytes: std::sync::Arc<[u8]> = vec![0, 1, 255, 42].into();
    let input = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input {
                content: vec![Content::Image {
                    media_type: "image/png".into(),
                    data: bytes.clone(),
                }],
            },
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    let (_, active) = claim(&mut c, root.id);
    let mut reasoning = Part::new(PartBody::Reasoning {
        text: "".into(),
        elapsed_seconds: 0,
    });
    reasoning.provider = Some(ProviderData {
        tools_hash: None,
        route: "a".into(),
        protocol: "anthropic".into(),
        model: "m".into(),
        data: json!({"signature":"private"}),
    });
    let usage = Usage {
        input_tokens: 3,
        output_tokens: 4,
        generation_ms: 5,
    };
    confirm(&mut c, active.id, vec![reasoning.clone()], usage, &[]).unwrap();
    let queued = submit(&mut c, root.id, "next");
    let recovered_at = "2026-10-20T00:00:00.000000000Z";
    assert_eq!(recover(&mut c, recovered_at).unwrap(), 1);
    assert_eq!(
        recover(&mut c, "2026-10-21T00:00:00.000000000Z").unwrap(),
        0
    );
    let updated_at: String = c
        .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(updated_at, recovered_at);
    let restored = message(&c, active.id).unwrap();
    assert_eq!(restored.parts, vec![reasoning]);
    assert_eq!(restored.usage(), usage);
    assert_eq!(restored.result(), Some(&MessageResult::Interrupted));
    assert_eq!(pending(&c, root.id).unwrap()[0].id, queued.id);
    assert_eq!(
        message(&c, input.id).unwrap().input_content(),
        input.input_content()
    );
    let (blob, json): (Vec<u8>, String) = c
        .query_row(
            "SELECT i.data,p.payload FROM message_parts p JOIN part_images i ON i.part_id=p.id WHERE p.message_id=?1",
            [input.id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(blob, bytes.as_ref());
    assert!(
        !json.contains("\"data\":"),
        "image bytes must stay out of JSON"
    );
}

#[test]
fn parent_edges_and_queue_orders_cannot_be_rewritten() {
    let (mut c, root) = fixture();
    let (user, assistant) = complete(&mut c, root.id, "answer");
    assert!(c
        .execute(
            "UPDATE messages SET parent_id=?1,depth=2 WHERE id=?2",
            params![assistant.id.to_string(), user.id.to_string()]
        )
        .is_err());
    assert!(c
        .execute(
            "UPDATE messages SET queue_order=100 WHERE id=?1",
            [user.id.to_string()]
        )
        .is_err());
    assert!(c
        .execute(
            "UPDATE messages SET parent_id=NULL,depth=0 WHERE id=?1",
            [assistant.id.to_string()]
        )
        .is_err());
    assert_eq!(message(&c, user.id).unwrap(), user);
}

#[test]
fn failed_and_cancelled_compaction_preserve_the_model_history() {
    for progress in [
        ash_core::SummaryProgress::Failed {
            elapsed_seconds: 2,
            error: "model failed".into(),
        },
        ash_core::SummaryProgress::Cancelled { elapsed_seconds: 2 },
    ] {
        let (mut c, root) = fixture();
        submit(&mut c, root.id, "question");
        let (_, prefix) = claim(&mut c, root.id);
        let mut answer = Part::text("keep this answer");
        answer.provider = Some(ProviderData {
            tools_hash: None,
            route: "route".into(),
            protocol: "responses".into(),
            model: "model".into(),
            data: json!({"id": "continuation"}),
        });
        confirm(
            &mut c,
            prefix.id,
            vec![answer.clone()],
            Usage::default(),
            &[],
        )
        .unwrap();
        finish(
            &mut c,
            prefix.id,
            MessageResult::Yielded,
            TIME.into(),
            Usage::default(),
        )
        .unwrap();
        let compact = compact(&mut c, root.id).unwrap();
        let part = Part::new(PartBody::Summary { progress });
        confirm(
            &mut c,
            compact.id,
            vec![part.clone()],
            Usage::default(),
            &[],
        )
        .unwrap();
        let messages = context(&c, root.id).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].parts, vec![answer]);
        assert_eq!(messages[2].parts, vec![part]);
    }
}

#[test]
fn summaries_and_history_only_reference_their_own_parent_path() {
    let (mut c, root) = fixture();
    let (_, prefix) = complete(&mut c, root.id, "shared");
    let (_, old) = complete(&mut c, root.id, "old");
    let new = fork_at(&mut c, root.session_id, Some(prefix.id));
    submit(&mut c, new.id, "new");
    let (_, active) = claim(&mut c, new.id);
    let bad = Part::new(PartBody::Summary {
        progress: ash_core::SummaryProgress::Finished {
            text: "wrong branch".into(),
            covered_part: None,
            covered_through: old.id,
            elapsed_seconds: 0,
        },
    });
    assert!(confirm(&mut c, active.id, vec![bad], Usage::default(), &[]).is_err());
    let good = Part::new(PartBody::Summary {
        progress: ash_core::SummaryProgress::Finished {
            text: "prefix summary".into(),
            covered_part: None,
            covered_through: prefix.id,
            elapsed_seconds: 0,
        },
    });
    confirm(&mut c, active.id, vec![good.clone()], Usage::default(), &[]).unwrap();
    assert_eq!(message(&c, active.id).unwrap().parts, vec![good]);
    let history = history(&c, new.id).unwrap();
    assert_eq!(history.len(), 4);
    assert_eq!(history[1].id, prefix.id);
    assert_eq!(history[3].id, active.id);
    assert!(!history.iter().any(|message| message.id == old.id));
}

#[test]
fn model_context_stops_before_covered_images_and_invalidates_only_old_continuations() {
    let (mut c, root) = fixture();
    let image = Content::Image {
        media_type: "image/png".into(),
        data: vec![42; 1024 * 1024].into(),
    };
    enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input {
                content: vec![image],
            },
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap();
    let (_, prefix) = claim(&mut c, root.id);
    finish(
        &mut c,
        prefix.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    submit(&mut c, root.id, "after prefix");
    let (_, active) = claim(&mut c, root.id);
    let mut old = Part::new(PartBody::Reasoning {
        text: "old".into(),
        elapsed_seconds: 0,
    });
    old.provider = Some(ProviderData {
        tools_hash: None,
        route: "a".into(),
        protocol: "responses".into(),
        model: "m".into(),
        data: json!({"encrypted_content":"old"}),
    });
    let mut new = old.clone();
    new.id = PartId::new();
    let summary = Part::new(PartBody::Summary {
        progress: ash_core::SummaryProgress::Finished {
            text: "prefix image summarized".into(),
            covered_part: None,
            covered_through: prefix.id,
            elapsed_seconds: 0,
        },
    });
    confirm(
        &mut c,
        active.id,
        vec![old, summary, new.clone()],
        Usage::default(),
        &[],
    )
    .unwrap();
    finish(
        &mut c,
        active.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let (projected, _, stats) = measure(&mut c, |c| context(c, root.id).unwrap());
    assert_eq!(stats.statements, 4);
    assert_eq!(projected.len(), 2);
    assert!(projected
        .iter()
        .flat_map(|m| &m.parts)
        .all(|p| !matches!(p.body, PartBody::Image { .. })));
    assert!(projected[1].parts[0].provider.is_none());
    assert_eq!(projected[1].parts[2], new);
    assert!(message(&c, active.id).unwrap().parts[0].provider.is_some());
    let new_branch = fork_at(&mut c, root.session_id, Some(active.id));
    let fork_context = context(&c, new_branch.id).unwrap();
    assert!(fork_context
        .iter()
        .flat_map(|m| &m.parts)
        .all(|p| p.provider.is_none()));
    assert_eq!(message(&c, active.id).unwrap().parts[2], new);
    let plan = plan(
        &c,
        CONTEXT,
        params![
            active.id.to_string(),
            root.session_id.to_string(),
            root.id.to_string()
        ],
    );
    assert!(plan.contains("message_summaries"), "{plan}");
    assert!(!plan.contains("SCAN messages"), "{plan}");
}

fn plan(c: &Connection, sql: &str, params: impl rusqlite::Params) -> String {
    let mut s = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    s.query_map(params, |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n")
}
#[test]
fn history_queue_and_parts_queries_use_indexes() {
    let (mut c, root) = fixture();
    let (_, head) = complete(&mut c, root.id, "answer");
    let history_plan = plan(
        &c,
        PATH,
        params![head.id.to_string(), root.session_id.to_string()],
    );
    assert!(!history_plan.contains("SCAN messages"), "{history_plan}");
    assert!(
        history_plan.contains("SEARCH m USING INDEX sqlite_autoindex_messages_"),
        "{history_plan}"
    );
    let queue_plan = plan(&c, QUEUE, [root.id.to_string()]);
    assert!(queue_plan.contains("messages_queue"), "{queue_plan}");
    let parts_plan = plan(&c, PARTS, [encode(&vec![head.id]).unwrap()]);
    assert!(
        parts_plan.contains("SEARCH p USING INDEX sqlite_autoindex_message_parts_"),
        "{parts_plan}"
    );
    let images_plan = plan(&c, IMAGES, [encode(&vec![head.id]).unwrap()]);
    assert!(
        images_plan.contains("SEARCH p USING INDEX sqlite_autoindex_message_parts_"),
        "{images_plan}"
    );
    assert!(
        images_plan.contains("SEARCH i USING INDEX sqlite_autoindex_part_images_"),
        "{images_plan}"
    );
    let children_plan = plan(
        &c,
        "SELECT id FROM messages WHERE session_id=?1 AND parent_id=?2",
        params![root.session_id.to_string(), head.id.to_string()],
    );
    assert!(
        children_plan.contains("messages_children"),
        "{children_plan}"
    );
}

#[test]
fn deleting_messages_and_branches_uses_indexes_for_incoming_references() {
    let (mut c, root) = fixture();
    let (_, head) = complete(&mut c, root.id, "answer");
    let messages = plan(
        &c,
        "DELETE FROM messages WHERE id=?1",
        [head.id.to_string()],
    );
    for index in [
        "branches_fork",
        "branches_head",
        "messages_delivery_by",
        "message_coverage",
    ] {
        assert!(messages.contains(index), "{messages}");
    }
    let branches = plan(
        &c,
        "DELETE FROM branches WHERE id=?1",
        [root.id.to_string()],
    );
    assert!(!branches.contains("SCAN sessions"), "{branches}");
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QueryStats {
    statements: usize,
    rows: usize,
    fullscan_steps: i32,
    vm_steps: i32,
}
thread_local! {static QUERY_STATS: std::cell::Cell<QueryStats> = const {std::cell::Cell::new(QueryStats{statements:0,rows:0,fullscan_steps:0,vm_steps:0})};}
fn measure<T>(
    c: &mut Connection,
    read: impl FnOnce(&mut Connection) -> T,
) -> (T, std::time::Duration, QueryStats) {
    use rusqlite::trace::TraceEventCodes;
    QUERY_STATS.set(QueryStats::default());
    c.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT
            | TraceEventCodes::SQLITE_TRACE_ROW
            | TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(|event| {
            QUERY_STATS.set(QUERY_STATS.get().updated(event));
        }),
    );
    let start = Instant::now();
    let value = read(c);
    let elapsed = start.elapsed();
    c.trace_v2(TraceEventCodes::empty(), None);
    (value, elapsed, QUERY_STATS.get())
}
impl QueryStats {
    fn updated(mut self, event: rusqlite::trace::TraceEvent<'_>) -> Self {
        use rusqlite::{trace::TraceEvent, StatementStatus};
        match event {
            TraceEvent::Stmt(..) => self.statements += 1,
            TraceEvent::Row(..) => self.rows += 1,
            TraceEvent::Profile(statement, _) => {
                self.fullscan_steps += statement.get_status(StatementStatus::FullscanStep);
                self.vm_steps += statement.get_status(StatementStatus::VmStep);
            }
            _ => {}
        }
        self
    }
}

#[test]
#[ignore = "performance fixture; run with --release --ignored --nocapture"]
fn unrelated_branches_do_not_increase_path_reads_or_copy_large_images() {
    let (mut c, root) = fixture();
    let data: std::sync::Arc<[u8]> = vec![42; 1024 * 1024].into();
    enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Active,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input {
                content: vec![Content::Image {
                    media_type: "image/png".into(),
                    data,
                }],
            },
            origin: ash_core::InputOrigin::User,
            reply_to: None,
            created_at: TIME.into(),
        },
    )
    .unwrap();
    let (_, first) = claim(&mut c, root.id);
    finish(
        &mut c,
        first.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    for _ in 0..1000 {
        complete(&mut c, root.id, "long shared prefix");
    }
    let head = branch(&c, root.id).unwrap().head_message_id.unwrap();
    let (baseline, read_before, stats_before) = measure(&mut c, |c| history(c, root.id).unwrap());
    let before = (count(&c, "messages"), count(&c, "message_parts"));
    let start = Instant::now();
    for _ in 0..2000 {
        fork_at(&mut c, root.session_id, Some(head));
    }
    let forks_elapsed = start.elapsed();
    assert_eq!((count(&c, "messages"), count(&c, "message_parts")), before);
    for _ in 0..1000 {
        let sibling = fork_at(&mut c, root.session_id, Some(head));
        complete(&mut c, sibling.id, "unrelated sibling output");
        submit(&mut c, sibling.id, "unrelated queued input");
    }
    fork_at(&mut c, root.session_id, Some(head));
    let current = selected(&c, root.session_id).unwrap().0;
    let (after, read_after, stats_after) = measure(&mut c, |c| history(c, current).unwrap());
    assert_eq!(
        (
            stats_before.statements,
            stats_before.rows,
            stats_before.fullscan_steps
        ),
        (
            stats_after.statements,
            stats_after.rows,
            stats_after.fullscan_steps
        ),
    );
    assert_eq!(stats_after.statements, 5);
    assert_eq!(stats_after.rows, 4005);
    assert_eq!(after, baseline);
    assert_eq!(after.len(), 2002);
    let image_bytes: i64 = c
        .query_row("SELECT sum(length(data)) FROM part_images", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(image_bytes, 1024 * 1024);
    eprintln!("path messages={}, parts={}, branches={}, image_bytes={image_bytes}, read_before={read_before:?}, read_after={read_after:?}, forks_2000={forks_elapsed:?}; query_before={stats_before:?}, query_after={stats_after:?}",after.len(),after.iter().map(|m|m.parts.len()).sum::<usize>(),count(&c,"branches"));
}

#[test]
fn complete_messages_roundtrip_in_parent_order_and_remain_sealed() {
    let (mut c, mut branch) = fixture();
    let mut input = Message::input(
        MessageId::new(),
        branch.session_id,
        branch.id,
        Input::user("question"),
        QueueOrder(1),
        TIME.into(),
    );
    let mut assistant = branch
        .claim(&mut input, MessageId::new(), TIME.into())
        .unwrap();
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 3,
        generation_ms: 12,
    };
    assistant
        .confirm(
            vec![Part::new(PartBody::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
                alt: Some("answer".into()),
            })],
            usage,
        )
        .unwrap();
    assistant
        .finish(MessageResult::Yielded, TIME.into(), usage)
        .unwrap();
    let mut summary = Message::compaction(MessageId::new(), &branch, TIME.into());
    summary
        .confirm(
            vec![Part::new(PartBody::Summary {
                progress: ash_core::SummaryProgress::Finished {
                    text: "summary".into(),
                    covered_part: None,
                    covered_through: assistant.id,
                    elapsed_seconds: 0,
                },
            })],
            usage,
        )
        .unwrap();
    summary
        .finish(MessageResult::Yielded, TIME.into(), usage)
        .unwrap();
    let expected = [input, assistant, summary];
    let tx = c.transaction().unwrap();
    // The claimed user points forward to an assistant inserted later in this transaction.
    for (depth, value) in expected.iter().enumerate() {
        insert_message(&tx, value, Some(depth as i64)).unwrap();
        assert_eq!(message(&tx, value.id).unwrap(), *value);
    }
    tx.commit().unwrap();
    for value in &expected {
        assert_eq!(message(&c, value.id).unwrap(), *value);
        assert!(insert_parts(&c, value.id, value.parts.len(), &[Part::text("late")]).is_err());
    }
    assert_eq!(count(&c, "part_images"), 1);
    assert!(c
        .execute(
            "INSERT INTO part_images(part_id,position,data) VALUES(?1,1,?2)",
            params![expected[1].parts[0].id.to_string(), vec![4_u8]],
        )
        .is_err());
}

#[test]
fn inserting_running_message_preserves_confirmed_usage_and_allows_more_output() {
    let (mut c, mut branch) = fixture();
    let mut input = Message::input(
        MessageId::new(),
        branch.session_id,
        branch.id,
        Input::user("question"),
        QueueOrder(1),
        TIME.into(),
    );
    let mut assistant = branch
        .claim(&mut input, MessageId::new(), TIME.into())
        .unwrap();
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 3,
        generation_ms: 12,
    };
    assistant.confirm(vec![Part::text("first")], usage).unwrap();
    let tx = c.transaction().unwrap();
    insert_message(&tx, &input, Some(0)).unwrap();
    insert_message(&tx, &assistant, Some(1)).unwrap();
    tx.commit().unwrap();
    assert_eq!(message(&c, assistant.id).unwrap(), assistant);
    confirm(&mut c, assistant.id, vec![Part::text("next")], usage, &[]).unwrap();
    assert_eq!(message(&c, assistant.id).unwrap().parts.len(), 2);
}

#[test]
fn failed_complete_insertion_rolls_back_header_parts_and_images() {
    let (mut c, branch) = fixture();
    let input = Message::input(
        MessageId::new(),
        branch.session_id,
        branch.id,
        Input {
            content: vec![Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }],
        },
        QueueOrder(1),
        TIME.into(),
    );
    let before = input.clone();
    c.execute_batch(
        "CREATE TRIGGER fail_delivery BEFORE UPDATE OF delivery_kind ON messages
        BEGIN SELECT RAISE(ABORT,'injected delivery failure'); END;",
    )
    .unwrap();
    let mut withdrawn = input;
    withdrawn.withdraw(TIME.into()).unwrap();
    {
        let tx = c.transaction().unwrap();
        assert!(insert_message(&tx, &withdrawn, None).is_err());
        // The failure happens after content insertion, so dropping the transaction
        // must remove the header, Part and image together.
        assert_eq!(count(&tx, "part_images"), 1);
    }
    for table in ["messages", "message_parts", "part_images"] {
        assert_eq!(count(&c, table), 0);
    }
    c.execute_batch("DROP TRIGGER fail_delivery;").unwrap();
    let tx = c.transaction().unwrap();
    insert_message(&tx, &withdrawn, None).unwrap();
    tx.commit().unwrap();
    assert_eq!(message(&c, withdrawn.id).unwrap(), withdrawn);
    assert_eq!(withdrawn.parts, before.parts);
}

#[test]
fn overview_projects_bounded_content_without_loading_images_or_provider_data() {
    use ash_core::SummaryProgress;
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, assistant) = claim(&mut c, root.id);
    let mut bodies = vec![
        PartBody::Text {
            text: "界🦀".repeat(100_000),
        },
        PartBody::Reasoning {
            text: "reason".repeat(100_000),
            elapsed_seconds: 90,
        },
        PartBody::Image {
            media_type: "image/png".into(),
            data: vec![42; 1_000_000].into(),
            alt: Some("image".repeat(100_000)),
        },
        PartBody::Summary {
            progress: SummaryProgress::Running {
                started_at: TIME.into(),
            },
        },
        PartBody::Summary {
            progress: SummaryProgress::Finished {
                text: "summary".repeat(100_000),
                covered_part: None,
                covered_through: assistant.id,
                elapsed_seconds: 1,
            },
        },
        PartBody::Summary {
            progress: SummaryProgress::Failed {
                error: "error".repeat(100_000),
                elapsed_seconds: 1,
            },
        },
        PartBody::Summary {
            progress: SummaryProgress::Cancelled { elapsed_seconds: 1 },
        },
    ];
    for progress in [
        ToolProgress::Preparing {
            input_text: "input".repeat(100_000),
        },
        ToolProgress::Running {
            input: json!({"reply_mode":"sync","message":"input".repeat(100_000)}),
        },
        ToolProgress::Finished {
            input: json!({}),
            result: Ok(ToolOutput::from("output".repeat(100_000))),
        },
        ToolProgress::Finished {
            input: json!({}),
            result: Err("error".repeat(100_000)),
        },
    ] {
        bodies.push(PartBody::Tool {
            preview: Default::default(),
            name: "send_message".into(),
            call_id: ToolCallId::new(),
            progress,
        });
    }
    for (position, body) in bodies.into_iter().enumerate() {
        let mut part = Part::new(body);
        part.provider = Some(ProviderData {
            tools_hash: None,
            route: "private".into(),
            protocol: "private".into(),
            model: "private".into(),
            data: json!({"secret":"provider".repeat(100_000)}),
        });
        insert_parts(&c, assistant.id, position, std::slice::from_ref(&part)).unwrap();
        let (preview, _, stats) = measure(&mut c, |c| head_preview(c, root.session_id).unwrap());
        assert_eq!(preview, crate::StepPreview::from_part(&part));
        assert!(encode(&preview).unwrap().len() < 2_000);
        assert_eq!(stats.statements, 1, "overview must not query images");
        assert_eq!(stats.rows, 1);
    }
    // Internal context facts must not replace the representative public step.
    let before = head_preview(&c, root.session_id).unwrap();
    insert_parts(
        &c,
        assistant.id,
        99,
        &[Part::new(PartBody::ContextBaseline { values: vec![] })],
    )
    .unwrap();
    assert_eq!(head_preview(&c, root.session_id).unwrap(), before);
}

#[test]
fn mixed_large_process_preserves_overview_capabilities_and_every_public_fact() {
    use crate::{MessagePhase, ProcessPosition};
    use ash_core::{ContextUpdate, InstructionFile, SummaryProgress};
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "mixed execution");
    let (_, assistant) = claim(&mut c, root.id);
    let report = submit(&mut c, root.id, "received report");
    let received = Part::new(PartBody::Received {
        input_ids: vec![report.id],
    });
    let mut parts = vec![Part::new(PartBody::ContextBaseline { values: vec![] })];
    parts.extend((0..990).map(|_| {
        Part::new(PartBody::Reasoning {
            text: "large thought ".repeat(200),
            elapsed_seconds: 1,
        })
    }));
    parts.extend((0..4).map(|_| tool()));
    parts.extend([
        Part::new(PartBody::Context {
            update: ContextUpdate::Instructions {
                files: vec![InstructionFile {
                    path: "AGENTS.md".into(),
                    body: "large context ".repeat(40_000),
                }],
            },
        }),
        Part::new(PartBody::Summary {
            progress: SummaryProgress::Finished {
                text: "summary ".repeat(200),
                covered_through: input.id,
                covered_part: None,
                elapsed_seconds: 2,
            },
        }),
        Part::new(PartBody::Summary {
            progress: SummaryProgress::Failed {
                error: "visible failure".into(),
                elapsed_seconds: 3,
            },
        }),
        received.clone(),
        Part::new(PartBody::Image {
            media_type: "image/png".into(),
            data: vec![1; 1024 * 1024].into(),
            alt: Some("public image".into()),
        }),
        Part::text(" \n\u{2003}"),
    ]);
    let expected: Vec<_> = parts.iter().skip(1).map(|part| part.id).collect();
    confirm(
        &mut c,
        assistant.id,
        parts,
        Usage::default(),
        &[Consumption {
            input: report.id,
            part: received.id,
        }],
    )
    .unwrap();
    let (overview, _, stats) = measure(&mut c, |c| {
        public_message(c, root.session_id, assistant.id).unwrap()
    });
    assert_eq!(overview.overview.tool_count, 4);
    assert_eq!(overview.overview.process_count, 998);
    assert!(
        overview.overview.copy.is_none(),
        "Blank last Text must not enable copying"
    );
    assert!(
        overview.overview.has_output,
        "Tools and image retain regeneration capability"
    );
    assert_eq!(overview.overview.phase, MessagePhase::Working);
    assert_eq!(
        overview.parts.len(),
        2,
        "Failed summary and final Text stay visible"
    );
    assert!(serde_json::to_vec(&overview).unwrap().len() < 4096);
    assert_eq!(
        stats.rows, 7,
        "Header, overview, flags and two visible Parts: {stats:?}"
    );
    assert_eq!(stats.fullscan_steps, 0);
    assert_eq!(
        overview.overview,
        crate::MessageView::new(&message(&c, assistant.id).unwrap()).overview
    );
    let mut page = process_page(
        &c,
        root.session_id,
        assistant.id,
        ProcessPosition::Latest,
        &[],
    )
    .unwrap();
    let mut seen: Vec<_> = page.parts.iter().map(|part| part.id).collect();
    while let Some(cursor) = page.range.before {
        page = process_page(
            &c,
            root.session_id,
            assistant.id,
            ProcessPosition::Before { cursor },
            &[],
        )
        .unwrap();
        assert!(!page.parts.is_empty());
        assert!(page.parts.len() <= crate::PROCESS_LIMIT);
        let mut previous: Vec<_> = page.parts.iter().map(|part| part.id).collect();
        previous.extend(seen);
        seen = previous;
    }
    assert_eq!(seen, expected);
}
