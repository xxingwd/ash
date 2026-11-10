use super::*;
mod context;
mod edit;
use ash_core::{AshError, Content, ProviderData, ToolCallId, ToolOutput, ToolProgress};
use serde_json::json;
use std::time::Instant;

const TIME: &str = "2026-10-19T00:00:00.000000000Z";

#[test]
fn debug_messages_include_inactive_branches_and_withdrawn_inputs() {
    let (mut c, root) = fixture();
    let (_, shared) = complete(&mut c, root.id, "shared answer");
    let (_, old) = complete(&mut c, root.id, "old branch");
    let withdrawn = submit(&mut c, root.id, "withdrawn");
    withdraw(&mut c, root.session_id, withdrawn.id, TIME.into()).unwrap();
    let fork = fork_at(&mut c, root.session_id, Some(shared.id));
    let (_, new) = complete(&mut c, fork.id, "new branch");
    let all = debug_messages(&c, root.session_id, None, None).unwrap();
    assert_eq!(all.messages.len(), 7);
    assert!(all.messages.iter().any(|message| message.id == old.id));
    assert!(all.messages.iter().any(|message| message.id == withdrawn.id
        && matches!(
            message.state,
            MessageState::Input {
                delivery: Delivery::Withdrawn { .. },
                ..
            }
        )));
    let filtered = debug_messages(&c, root.session_id, Some(fork.id), None).unwrap();
    let ids: Vec<_> = filtered.messages.iter().map(|message| message.id).collect();
    assert!(ids.contains(&shared.id) && ids.contains(&new.id));
    assert!(!ids.contains(&old.id) && !ids.contains(&withdrawn.id));
    assert_eq!(all.messages[0].preview, "new branch");
}

#[test]
fn debug_messages_paginate_by_insertion_order_without_loading_payloads() {
    let (mut c, root) = fixture();
    let ids: Vec<_> = (0..45)
        .map(|index| submit(&mut c, root.id, &format!("input {index}")).id)
        .collect();
    let first = debug_messages(&c, root.session_id, None, None).unwrap();
    assert_eq!(first.messages.len(), 20);
    assert_eq!(first.messages[0].id, ids[44]);
    let second = debug_messages(&c, root.session_id, None, first.before).unwrap();
    let third = debug_messages(&c, root.session_id, None, second.before).unwrap();
    let actual: Vec<_> = first
        .messages
        .iter()
        .chain(&second.messages)
        .chain(&third.messages)
        .map(|message| message.id)
        .collect();
    assert_eq!(actual, ids.into_iter().rev().collect::<Vec<_>>());
    assert!(third.before.is_none());
}

#[test]
fn debug_messages_seek_the_session_index_without_sorting_headers() {
    let (c, root) = fixture();
    let plan = plan(
        &c,
        DEBUG_MESSAGES,
        params![
            root.session_id.to_string(),
            i64::MAX,
            Option::<String>::None,
            Option::<String>::None,
            (crate::HISTORY_LIMIT + 1) as i64
        ],
    );
    assert!(
        plan.contains("SEARCH m USING INDEX messages_session (session_id=? AND rowid<?)"),
        "{plan}"
    );
    assert!(!plan.contains("USE TEMP B-TREE"), "{plan}");
}

#[test]
fn debug_messages_page_work_does_not_grow_with_session_history() {
    let (mut c, root) = fixture();
    for _ in 0..30 {
        submit(&mut c, root.id, "initial input");
    }
    let (_, _, baseline) = measure(&mut c, |c| {
        debug_messages(c, root.session_id, None, None).unwrap()
    });
    for _ in 0..400 {
        submit(&mut c, root.id, "additional input");
    }
    let (page, _, after) = measure(&mut c, |c| {
        debug_messages(c, root.session_id, None, None).unwrap()
    });
    assert_eq!(page.messages.len(), crate::HISTORY_LIMIT);
    assert_eq!(after.fullscan_steps, 0, "{after:?}");
    assert!(
        after.vm_steps <= baseline.vm_steps * 2,
        "page work grew with session history: {baseline:?} -> {after:?}"
    );
}

#[test]
fn debug_branch_page_work_does_not_grow_with_unrelated_messages() {
    let (mut c, root) = fixture();
    let (input, shared) = complete(&mut c, root.id, "shared answer");
    let target = fork_at(&mut c, root.session_id, Some(shared.id));
    let detached: Vec<_> = (0..45)
        .map(|index| submit(&mut c, target.id, &format!("detached {index}")).id)
        .collect();
    withdraw(&mut c, root.session_id, detached[10], TIME.into()).unwrap();
    let read = |c: &mut Connection| {
        let mut ids = Vec::new();
        let mut before = None;
        loop {
            let page = debug_messages(c, root.session_id, Some(target.id), before).unwrap();
            ids.extend(page.messages.iter().map(|message| message.id));
            before = page.before;
            if before.is_none() {
                return ids;
            }
        }
    };
    let (before, _, baseline) = measure(&mut c, read);
    let mut expected: Vec<_> = detached.into_iter().rev().collect();
    expected.extend([shared.id, input.id]);
    assert_eq!(before, expected);
    let sibling = fork_at(&mut c, root.session_id, Some(shared.id));
    for _ in 0..400 {
        submit(&mut c, sibling.id, "unrelated input");
    }
    let (after, _, stats) = measure(&mut c, read);
    assert_eq!(after, expected);
    eprintln!("branch pages: {baseline:?} -> {stats:?}");
    assert!(
        stats.vm_steps <= baseline.vm_steps * 2,
        "branch page work grew with unrelated messages: {baseline:?} -> {stats:?}"
    );
}

#[test]
fn debug_branch_pages_do_not_scan_many_sibling_branches() {
    let (mut c, root) = fixture();
    let (input, shared) = complete(&mut c, root.id, "shared answer");
    let target = fork_at(&mut c, root.session_id, Some(shared.id));
    let (target_input, target_head) = complete(&mut c, target.id, "target answer");
    let detached: Vec<_> = (0..45)
        .map(|index| submit(&mut c, target.id, &format!("detached {index}")).id)
        .collect();
    withdraw(&mut c, root.session_id, detached[10], TIME.into()).unwrap();
    let read = |c: &mut Connection| {
        let mut ids = Vec::new();
        let mut before = None;
        loop {
            let page = debug_messages(c, root.session_id, Some(target.id), before).unwrap();
            ids.extend(page.messages.iter().map(|message| message.id));
            before = page.before;
            if before.is_none() {
                return ids;
            }
        }
    };
    let (initial, _, baseline) = measure(&mut c, read);
    let mut expected: Vec<_> = detached.into_iter().rev().collect();
    expected.extend([target_head.id, target_input.id, shared.id, input.id]);
    assert_eq!(initial, expected);
    for _ in 0..300 {
        let sibling = fork_at(&mut c, root.session_id, Some(shared.id));
        complete(&mut c, sibling.id, "unrelated answer");
        submit(&mut c, sibling.id, "unrelated detached input");
    }
    // Check both the default estimates and the planner's persisted statistics.
    for analyzed in [false, true] {
        if analyzed {
            c.execute_batch("ANALYZE").unwrap();
        }
        let (actual, _, stats) = measure(&mut c, read);
        assert_eq!(actual, expected);
        assert!(
            stats.vm_steps <= baseline.vm_steps * 2,
            "branch page work grew with siblings (analyzed={analyzed}): {baseline:?} -> {stats:?}\n{}",
            plan(
                &c,
                DEBUG_BRANCH_MESSAGES,
                params![
                    target.id.to_string(),
                    i64::MAX,
                    i64::MAX,
                    (crate::HISTORY_LIMIT + 1) as i64,
                    true
                ]
            )
        );
    }
}

#[test]
fn debug_branch_pages_skip_deep_own_and_inherited_prefixes() {
    let (mut c, root) = fixture();
    for _ in 0..30 {
        complete(&mut c, root.id, "initial history");
    }
    let (_, _, baseline) = measure(&mut c, |c| {
        debug_messages(c, root.session_id, Some(root.id), None).unwrap()
    });
    for _ in 0..400 {
        complete(&mut c, root.id, "additional history");
    }
    let head = branch(&c, root.id).unwrap().head_message_id;
    let fork = fork_at(&mut c, root.session_id, head);
    for analyzed in [false, true] {
        if analyzed {
            c.execute_batch("ANALYZE").unwrap();
        }
        for target in [root.id, fork.id] {
            let (page, _, stats) = measure(&mut c, |c| {
                debug_messages(c, root.session_id, Some(target), None).unwrap()
            });
            assert_eq!(page.messages.len(), crate::HISTORY_LIMIT);
            assert!(
                stats.vm_steps <= baseline.vm_steps * 2,
                "deep branch page grew (analyzed={analyzed}): {baseline:?} -> {stats:?}"
            );
        }
    }
}

#[test]
fn debug_branch_pages_preserve_insertion_order_for_old_queued_inputs_and_nested_forks() {
    let (mut c, root) = fixture();
    let queued: Vec<_> = (0..35)
        .map(|index| submit(&mut c, root.id, &format!("queued {index}")))
        .collect();
    for _ in 0..34 {
        let (_, assistant) = claim(&mut c, root.id);
        finish(
            &mut c,
            assistant.id,
            MessageResult::Yielded,
            TIME.into(),
            Usage::default(),
        )
        .unwrap();
    }
    // The fork input was inserted before every assistant, including its parent.
    let fork = fork_at(&mut c, root.session_id, Some(queued[30].id));
    let (fork_input, _) = complete(&mut c, fork.id, "fork suffix");
    submit(&mut c, fork.id, "fork queue");
    let nested = fork_at(&mut c, root.session_id, Some(fork_input.id));
    complete(&mut c, nested.id, "nested suffix");
    let earlier = fork_at(&mut c, root.session_id, Some(queued[20].id));
    for target in [root.id, fork.id, nested.id, earlier.id] {
        assert_debug_branch_pages_match_parent_path(&c, root.session_id, target);
    }
}

fn assert_debug_branch_pages_match_parent_path(
    c: &Connection,
    session: SessionId,
    target: BranchId,
) {
    let head = branch(c, target).unwrap().head_message_id;
    let expected = query(
        c,
        "WITH RECURSIVE path(id,parent_id) AS (
                SELECT id,parent_id FROM messages WHERE id=?1
                UNION ALL SELECT m.id,m.parent_id FROM messages m JOIN path p ON m.id=p.parent_id
            ) SELECT m.id FROM messages m WHERE m.id IN (SELECT id FROM path)
                OR (m.branch_id=?2 AND m.depth IS NULL) ORDER BY m.rowid DESC",
        params![head.map(|id| id.to_string()), target.to_string()],
        |row| id::<MessageId>(row, "id"),
    )
    .unwrap();
    let mut actual = Vec::new();
    let mut before = None;
    loop {
        let page = debug_messages(c, session, Some(target), before).unwrap();
        actual.extend(page.messages.into_iter().map(|message| message.id));
        before = page.before;
        if before.is_none() {
            break;
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn debug_messages_reject_foreign_cursors_and_branches() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "input");
    let foreign = Branch::root(BranchId::new(), SessionId::new());
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO sessions(id,selected_branch_id) VALUES(?1,?2)",
        params![foreign.session_id.to_string(), foreign.id.to_string()],
    )
    .unwrap();
    create_root(&tx, &foreign).unwrap();
    tx.commit().unwrap();
    let foreign_input = submit(&mut c, foreign.id, "foreign input");
    for result in [
        debug_messages(&c, root.session_id, Some(foreign.id), None),
        debug_messages(&c, root.session_id, None, Some(foreign_input.id)),
    ] {
        assert!(matches!(result, Err(AshError::App(AppError::NotFound))));
    }
    assert!(debug_messages(&c, SessionId::new(), None, Some(input.id)).is_err());
    assert!(debug_messages(&c, root.session_id, Some(BranchId::new()), None).is_err());
    assert!(debug_messages(&c, root.session_id, None, Some(MessageId::new())).is_err());
}

#[test]
fn debug_messages_bound_unicode_previews_and_do_not_deserialize_private_payloads() {
    let (mut c, root) = fixture();
    let text = "调试🙂".repeat(100);
    let input = submit(&mut c, root.id, &text);
    let (_, assistant) = claim(&mut c, root.id);
    let part = tool();
    confirm(
        &mut c,
        assistant.id,
        vec![part.clone()],
        Usage::default(),
        &[],
    )
    .unwrap();
    c.execute_batch("DROP TRIGGER message_part_update").unwrap();
    c.execute(
        "UPDATE message_parts SET result_payload='broken',input_payload='broken',provider='broken' WHERE id=?1",
        [part.id.to_string()],
    )
    .unwrap();
    let page = debug_messages(&c, root.session_id, None, None).unwrap();
    assert_eq!(page.messages[0].id, assistant.id);
    assert!(page.messages[0].preview.is_empty());
    assert_eq!(page.messages[1].id, input.id);
    assert_eq!(
        page.messages[1].preview,
        text.chars().take(160).collect::<String>()
    );
}
fn history_page(
    c: &Connection,
    session: SessionId,
    branch: BranchId,
    position: crate::HistoryPosition,
) -> Result<crate::HistoryPage> {
    super::history_page(c, session, branch, position, crate::HistoryLimit::default())
}
#[test]
fn communications_derive_provenance_from_all_typed_input_origins() {
    use ash_core::{InputMode, InputOrigin};

    let (mut c, root) = fixture();
    c.execute_batch("ALTER TABLE sessions ADD COLUMN root_id TEXT")
        .unwrap();
    c.execute("UPDATE sessions SET root_id=id", []).unwrap();
    let user = submit(&mut c, root.id, "not a communication");
    let sources: Vec<_> = (0..23)
        .map(|index| {
            let source = MessageRef {
                session_id: SessionId::new(),
                message_id: MessageId::new(),
                part_id: (index % 3 == 0).then(PartId::new),
            };
            let origin = match index % 3 {
                0 => InputOrigin::Agent {
                    source: source.clone(),
                },
                1 => InputOrigin::AgentFinished {
                    execution: source.clone(),
                    result: MessageResult::Yielded,
                },
                _ => InputOrigin::RequestCancelled {
                    request: source.clone(),
                },
            };
            let message = enqueue(
                &mut c,
                Submission {
                    id: MessageId::new(),
                    branch_id: root.id,
                    mode: InputMode::Inject,
                    input: Input::user(format!("communication {index}")),
                    reply_to: None,
                    origin,
                    created_at: TIME.into(),
                },
            )
            .unwrap()
            .message;
            (message.id, source)
        })
        .collect();
    let latest = communication_page(&c, root.session_id, None).unwrap();
    assert_eq!(latest.entries.len(), crate::HISTORY_LIMIT);
    assert_eq!(latest.entries[0].text, "communication 3");
    let previous = communication_page(&c, root.session_id, latest.before).unwrap();
    assert!(previous.before.is_none());
    let actual: Vec<_> = previous
        .entries
        .into_iter()
        .chain(latest.entries)
        .map(|entry| (entry.id, entry.source))
        .collect();
    assert_eq!(actual, sources);
    let full = communications(&c, root.session_id).unwrap();
    assert_eq!(
        full.iter()
            .map(|message| (message.id, message.source().unwrap().clone()))
            .collect::<Vec<_>>(),
        sources
    );
    assert!(matches!(
        communication_page(&c, root.session_id, Some(user.id)),
        Err(AshError::App(AppError::Conflict))
    ));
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
            mode: ash_core::InputMode::Followup,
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
fn enqueue_updates_activity_only_for_new_followup_or_steer_inputs() {
    use ash_core::{InputMode, InputOrigin};

    let previous = "2026-10-18T00:00:00.000000000Z";
    let source = MessageRef {
        session_id: SessionId::new(),
        message_id: MessageId::new(),
        part_id: None,
    };
    for mode in [InputMode::Followup, InputMode::Steer, InputMode::Inject] {
        for origin in [
            InputOrigin::User,
            InputOrigin::Agent {
                source: source.clone(),
            },
        ] {
            let (mut c, root) = fixture();
            c.execute("UPDATE sessions SET updated_at=?1", [previous])
                .unwrap();
            let id = MessageId::new();
            for (created_at, inserted) in [(TIME, true), ("2026-10-20T00:00:00.000000000Z", false)]
            {
                let result = enqueue(
                    &mut c,
                    Submission {
                        mode,
                        id,
                        branch_id: root.id,
                        input: Input::user("question"),
                        origin: origin.clone(),
                        reply_to: None,
                        created_at: created_at.into(),
                    },
                )
                .unwrap();
                assert_eq!(result.inserted, inserted);
                let updated_at: String = c
                    .query_row("SELECT updated_at FROM sessions", [], |r| r.get(0))
                    .unwrap();
                let expected = if mode == InputMode::Inject {
                    previous
                } else {
                    TIME
                };
                assert_eq!(updated_at, expected, "mode={mode:?}, origin={origin:?}");
                assert_eq!(revision(&c, root.session_id), 1);
            }
        }
    }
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
            mode: ash_core::InputMode::Followup,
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
fn finish_clamps_the_execution_time_without_changing_session_activity() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "question");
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
    assert_eq!(updated_at, input.created_at);
}

#[test]
fn activity_does_not_move_back_when_new_input_is_older_than_recorded_activity() {
    let (mut c, root) = fixture();
    let at = "2026-10-21T00:00:00.000000000Z";
    record_submission(&c, root.session_id, at).unwrap();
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
                mode: ash_core::InputMode::Followup,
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
fn recovery_clamps_the_execution_time_without_changing_session_activity() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "question");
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
    assert_eq!(updated_at, input.created_at);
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
        (&first, TIME, before[0] + 1),
        (&second, TIME, before[1] + 1),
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
fn finish_revises_the_session_atomically_without_changing_activity() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "question");
    let (_, assistant) = claim(&mut c, root.id);
    let before = revision(&c, root.session_id);
    c.execute_batch(
        "CREATE TRIGGER reject_revision BEFORE UPDATE OF revision ON sessions
         BEGIN SELECT RAISE(ABORT,'reject revision'); END;",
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
    c.execute_batch(
        "DROP TRIGGER reject_revision;
         CREATE TRIGGER reject_activity BEFORE UPDATE OF updated_at ON sessions
         BEGIN SELECT RAISE(ABORT,'reject activity'); END;",
    )
    .unwrap();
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
    assert_eq!(updated_at, input.created_at);
    assert_eq!(revision(&c, root.session_id), before + 1);
    assert_eq!(
        message(&c, assistant.id).unwrap().result(),
        Some(&MessageResult::Yielded)
    );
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
            mode: ash_core::InputMode::Followup,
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
            mode: ash_core::InputMode::Followup,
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
            mode: ash_core::InputMode::Followup,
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
    withdraw(&mut c, root.session_id, first.id, TIME.into()).unwrap();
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
    let mut parts = vec![Part::new(PartBody::ContextBaseline {
        values: vec![],
        system: String::new(),
    })];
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
            mode: ash_core::InputMode::Steer,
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
            by: active.part_reference(part.id)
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
            mode: ash_core::InputMode::Followup,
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
    assert_eq!(updated_at, queued.created_at);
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
            mode: ash_core::InputMode::Followup,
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
    let parts_plan = plan(
        &c,
        PARTS,
        params![encode(&vec![head.id]).unwrap(), Option::<i64>::None],
    );
    assert!(
        parts_plan.contains("SEARCH p USING INDEX sqlite_autoindex_message_parts_"),
        "{parts_plan}"
    );
    let images_plan = plan(
        &c,
        IMAGES,
        params![encode(&vec![head.id]).unwrap(), Option::<i64>::None],
    );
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
            mode: ash_core::InputMode::Followup,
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
        &[Part::new(PartBody::ContextBaseline {
            values: vec![],
            system: String::new(),
        })],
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
    let report = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Steer,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input::user("received report"),
            reply_to: None,
            origin: ash_core::InputOrigin::Agent {
                source: assistant.reference(None),
            },
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    let received = Part::new(PartBody::Received {
        input_ids: vec![report.id],
    });
    let mut parts = vec![Part::new(PartBody::ContextBaseline {
        values: vec![],
        system: String::new(),
    })];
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
            }
            .into(),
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
    assert!(overview.overview.user_receipts.is_empty());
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

#[test]
fn automatic_start_skips_inject_but_resume_can_start_it() {
    let (mut c, root) = fixture();
    let inject = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Inject,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input::user("inject"),
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    assert!(claim_authorized(
        &mut c,
        root.id,
        MessageId::new(),
        TIME.into(),
        super::super::StartPermission::Queued
    )
    .unwrap()
    .is_none());
    let followup = submit(&mut c, root.id, "followup");
    let (claimed, execution) = claim_authorized(
        &mut c,
        root.id,
        MessageId::new(),
        TIME.into(),
        super::super::StartPermission::Resume,
    )
    .unwrap()
    .unwrap();
    assert_eq!(claimed.id, followup.id);
    assert_eq!(inbox(&c, root.id).unwrap()[0].id, inject.id);
    finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let (claimed, _) = claim_authorized(
        &mut c,
        root.id,
        MessageId::new(),
        TIME.into(),
        super::super::StartPermission::Resume,
    )
    .unwrap()
    .unwrap();
    assert_eq!(claimed.id, inject.id);
}

#[test]
fn receivable_input_work_does_not_grow_with_execution_history() {
    let stats: Vec<_> = [30, 430]
        .into_iter()
        .map(|history| {
            let (mut c, root) = fixture();
            for _ in 0..history {
                complete(&mut c, root.id, "past execution");
            }
            submit(&mut c, root.id, "start");
            let (_, execution) = claim(&mut c, root.id);
            for _ in 0..25 {
                submit(&mut c, root.id, "ordinary followup");
            }
            let (available, _, stats) = measure(&mut c, |c| {
                input_receivable(c, root.id, execution.id).unwrap()
            });
            assert!(!available);
            stats
        })
        .collect();
    eprintln!("receivable probes: {stats:?}");
    assert!(
        stats[1].vm_steps <= stats[0].vm_steps * 2,
        "receivable probe grew with execution history: {stats:?}"
    );
}

#[test]
fn receivable_input_requires_the_supplied_running_execution() {
    for mode in [ash_core::InputMode::Steer, ash_core::InputMode::Inject] {
        let (mut c, root) = fixture();
        submit(&mut c, root.id, "start");
        let (_, execution) = claim(&mut c, root.id);
        enqueue(
            &mut c,
            Submission {
                mode,
                id: MessageId::new(),
                branch_id: root.id,
                input: Input::user("receivable input"),
                reply_to: None,
                origin: ash_core::InputOrigin::User,
                created_at: TIME.into(),
            },
        )
        .unwrap();
        assert!(!input_receivable(&c, root.id, MessageId::new()).unwrap());
        assert!(!input_receivable(&c, BranchId::new(), execution.id).unwrap());
        assert!(input_receivable(&c, root.id, execution.id).unwrap());
        finish(
            &mut c,
            execution.id,
            MessageResult::Yielded,
            TIME.into(),
            Usage::default(),
        )
        .unwrap();
        assert!(!input_receivable(&c, root.id, execution.id).unwrap());
    }
}

#[test]
fn promoted_followup_keeps_original_identity_for_replay_and_reverts_on_finish() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let input = submit(&mut c, root.id, "queued");
    assert!(!input_receivable(&c, root.id, execution.id).unwrap());
    assert!(promote_input(&mut c, root.id, input.id, MessageId::new()).is_err());
    let super::super::InputPromotion::Changed(promoted) =
        promote_input(&mut c, root.id, input.id, execution.id).unwrap()
    else {
        panic!("first promotion must change the input");
    };
    assert_eq!(promoted.input_mode(), Some(ash_core::InputMode::Steer));
    assert_eq!(promoted.id, input.id);
    assert!(input_receivable(&c, root.id, execution.id).unwrap());
    assert_eq!(inbox(&c, root.id).unwrap()[0].id, input.id);
    let retry = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Followup,
            id: input.id,
            branch_id: root.id,
            input: input.input_content(),
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap();
    assert!(!retry.inserted);
    assert_eq!(retry.message.input_mode(), Some(ash_core::InputMode::Steer));
    finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    assert_eq!(
        message(&c, input.id).unwrap().input_mode(),
        Some(ash_core::InputMode::Followup)
    );
    assert!(!input_receivable(&c, root.id, execution.id).unwrap());
}

#[test]
fn withdrawing_promoted_followup_restores_original_mode() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let input = submit(&mut c, root.id, "queued");
    promote_input(&mut c, root.id, input.id, execution.id).unwrap();

    let withdrawn = withdraw(&mut c, root.session_id, input.id, TIME.into()).unwrap();
    assert_eq!(withdrawn.input_mode(), Some(ash_core::InputMode::Followup));
    assert!(matches!(
        withdrawn.delivery(),
        Some(Delivery::Withdrawn { .. })
    ));
    assert_eq!(message(&c, input.id).unwrap(), withdrawn);
    assert!(stored_message_header(&c, input.id)
        .unwrap()
        .promoted_by
        .is_none());
    assert!(!input_receivable(&c, root.id, execution.id).unwrap());

    let retry = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Followup,
            id: input.id,
            branch_id: root.id,
            input: input.input_content(),
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap();
    assert!(!retry.inserted);
    assert_eq!(retry.message, withdrawn);
}

#[test]
fn finish_and_recovery_preserve_withdrawn_original_modes() {
    for recovering in [false, true] {
        let (mut c, root) = fixture();
        submit(&mut c, root.id, "start");
        let (_, execution) = claim(&mut c, root.id);
        let input = submit(&mut c, root.id, "queued");
        promote_input(&mut c, root.id, input.id, execution.id).unwrap();
        withdraw(&mut c, root.session_id, input.id, TIME.into()).unwrap();

        if recovering {
            recover(&mut c, TIME).unwrap();
        } else {
            finish(
                &mut c,
                execution.id,
                MessageResult::Yielded,
                TIME.into(),
                Usage::default(),
            )
            .unwrap();
        }
        assert_eq!(
            message(&c, input.id).unwrap().input_mode(),
            Some(ash_core::InputMode::Followup)
        );
        assert!(stored_message_header(&c, input.id)
            .unwrap()
            .promoted_by
            .is_none());
    }
}

#[test]
fn repeated_promotion_is_a_replay_without_a_revision_or_payload_read() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let input = submit(&mut c, root.id, "queued");
    let revision = selected(&c, root.session_id).unwrap().1;
    assert!(matches!(
        promote_input(&mut c, root.id, input.id, execution.id).unwrap(),
        super::super::InputPromotion::Changed(_)
    ));
    assert_eq!(selected(&c, root.session_id).unwrap().1, revision + 1);
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET payload='broken' WHERE message_id=?1",
        [input.id.to_string()],
    )
    .unwrap();
    assert!(message_exists(&c, input.id).unwrap());
    assert!(!message_exists(&c, MessageId::new()).unwrap());
    assert!(matches!(
        promote_input(&mut c, root.id, input.id, execution.id).unwrap(),
        super::super::InputPromotion::Replay
    ));
    assert_eq!(selected(&c, root.session_id).unwrap().1, revision + 1);
}

#[test]
fn submission_header_conflicts_are_rejected_before_loading_parts() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "queued");
    c.execute_batch("DROP TRIGGER message_part_update;")
        .unwrap();
    c.execute(
        "UPDATE message_parts SET payload='broken' WHERE message_id=?1",
        [input.id.to_string()],
    )
    .unwrap();
    for (mode, reply_to, origin) in [
        (
            ash_core::InputMode::Steer,
            None,
            ash_core::InputOrigin::User,
        ),
        (
            ash_core::InputMode::Followup,
            Some(input.reference(None)),
            ash_core::InputOrigin::User,
        ),
        (
            ash_core::InputMode::Followup,
            None,
            ash_core::InputOrigin::Agent {
                source: input.reference(None),
            },
        ),
    ] {
        let result = enqueue(
            &mut c,
            Submission {
                mode,
                id: input.id,
                branch_id: root.id,
                input: input.input_content(),
                reply_to,
                origin,
                created_at: TIME.into(),
            },
        );
        assert!(matches!(
            result,
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
    }
}

#[test]
fn recovery_reverts_unconsumed_promotions() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let input = submit(&mut c, root.id, "queued");
    promote_input(&mut c, root.id, input.id, execution.id).unwrap();
    recover(&mut c, TIME).unwrap();
    assert_eq!(
        message(&c, input.id).unwrap().input_mode(),
        Some(ash_core::InputMode::Followup)
    );
}

#[test]
fn confirmation_rejects_followup_until_promoted_and_preserves_its_effective_mode() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let input = submit(&mut c, root.id, "followup");
    let part = Part::new(PartBody::Received {
        input_ids: vec![input.id],
    });
    let consumption = [Consumption {
        input: input.id,
        part: part.id,
    }];
    assert!(confirm(
        &mut c,
        execution.id,
        vec![part.clone()],
        Usage::default(),
        &consumption
    )
    .is_err());
    assert!(message(&c, execution.id).unwrap().parts.is_empty());
    promote_input(&mut c, root.id, input.id, execution.id).unwrap();
    confirm(
        &mut c,
        execution.id,
        vec![part],
        Usage::default(),
        &consumption,
    )
    .unwrap();
    finish(
        &mut c,
        execution.id,
        MessageResult::Yielded,
        TIME.into(),
        Usage::default(),
    )
    .unwrap();
    let consumed = message(&c, input.id).unwrap();
    assert_eq!(consumed.input_mode(), Some(ash_core::InputMode::Steer));
    assert!(matches!(
        consumed.delivery(),
        Some(Delivery::Consumed { .. })
    ));
}

#[test]
fn public_inputs_validate_scope_type_and_order() {
    let (mut c, root) = fixture();
    let first = submit(&mut c, root.id, "one");
    let second = submit(&mut c, root.id, "two");
    let values = public_inputs(&c, root.session_id, vec![second.id, first.id]).unwrap();
    assert_eq!(
        values.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![second.id, first.id]
    );
    assert!(public_inputs(&c, SessionId::new(), vec![first.id]).is_err());
    assert!(public_inputs(&c, root.session_id, vec![first.id, first.id]).is_err());
    assert!(public_inputs(&c, root.session_id, vec![MessageId::new()]).is_err());
    assert!(public_inputs(&c, root.session_id, vec![first.id; 33]).is_err());
    let (_, execution) = claim(&mut c, root.id);
    assert!(public_inputs(&c, root.session_id, vec![execution.id]).is_err());
}

#[tokio::test]
async fn copying_consumed_promotion_preserves_original_mode_and_maps_execution() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::super::Store::open(dir.path()).await.unwrap();
    let project = store
        .register_project(dir.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    let branch = BranchId::new();
    let at = super::super::now();
    store
        .create_session(crate::Session {
            id: session,
            project_id: project.id,
            parent_id: None,
            root_id: session,
            selected_branch_id: branch,
            name: "root".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            created_at: at.clone(),
            updated_at: at,
        })
        .await
        .unwrap();
    store
        .send(branch, MessageId::new(), Input::user("start"), None, None)
        .await
        .unwrap();
    let (_, execution) = store.claim(branch).await.unwrap().unwrap();
    let (input, _) = store
        .send(
            branch,
            MessageId::new(),
            Input::user("followup"),
            None,
            None,
        )
        .await
        .unwrap();
    store
        .promote_input(branch, input.id, execution.id)
        .await
        .unwrap();
    let part = Part::new(PartBody::Received {
        input_ids: vec![input.id],
    });
    store
        .confirm(
            execution.id,
            vec![part.clone()],
            Usage::default(),
            vec![(input.id, part.id)],
        )
        .await
        .unwrap();
    store
        .finish(execution.id, MessageResult::Yielded, Usage::default())
        .await
        .unwrap();
    let destination = SessionId::new();
    store.copy_session(session, destination).await.unwrap();
    let (raw_mode, promotion, delivery): (String, String, String) = store.call(move |c| {
        c.query_row("SELECT input_mode,steer_by,delivery_by FROM messages WHERE session_id=?1 AND steer_by IS NOT NULL", [destination.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(db)
    }).await.unwrap();
    assert_eq!(raw_mode, "followup");
    assert_eq!(promotion, delivery);
    assert_ne!(promotion, execution.id.to_string());
    store
        .call(move |c| {
            assert_debug_branch_pages_match_parent_path(c, session, branch);
            let copied_branch = selected(c, destination)?.0;
            assert_debug_branch_pages_match_parent_path(c, destination, copied_branch);
            Ok(())
        })
        .await
        .unwrap();
}

#[test]
fn persisted_receipts_include_only_users_in_original_queue_order() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let first = submit(&mut c, root.id, "first user");
    let agent = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Steer,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input::user("agent report"),
            reply_to: None,
            origin: ash_core::InputOrigin::Agent {
                source: execution.reference(None),
            },
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    let second = submit(&mut c, root.id, "second user");
    promote_input(&mut c, root.id, first.id, execution.id).unwrap();
    promote_input(&mut c, root.id, second.id, execution.id).unwrap();
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![first.id, agent.id, second.id],
    });
    confirm(
        &mut c,
        execution.id,
        vec![Part::text("before"), receipt.clone()],
        Usage::default(),
        &[
            Consumption {
                input: first.id,
                part: receipt.id,
            },
            Consumption {
                input: agent.id,
                part: receipt.id,
            },
            Consumption {
                input: second.id,
                part: receipt.id,
            },
        ],
    )
    .unwrap();
    let view = public_message(&c, root.session_id, execution.id).unwrap();
    assert_eq!(
        view.overview.user_receipts,
        vec![crate::UserReceipt {
            part_id: receipt.id,
            position: 1,
            input_ids: vec![first.id, second.id],
        }]
    );
    let stored = message(&c, execution.id).unwrap();
    assert_eq!(stored.parts[1].body, receipt.body);
    assert_eq!(message(&c, agent.id).unwrap().origin(), agent.origin());
}

#[test]
fn public_inputs_return_image_metadata_without_loading_image_blobs() {
    let (mut c, root) = fixture();
    let input = enqueue(
        &mut c,
        Submission {
            mode: ash_core::InputMode::Followup,
            id: MessageId::new(),
            branch_id: root.id,
            input: Input {
                content: vec![Content::Image {
                    media_type: "image/png".into(),
                    data: vec![42; 4096].into(),
                }],
            },
            reply_to: None,
            origin: ash_core::InputOrigin::User,
            created_at: TIME.into(),
        },
    )
    .unwrap()
    .message;
    c.execute_batch("DROP TABLE part_images").unwrap();
    let public = public_inputs(&c, root.session_id, vec![input.id]).unwrap();
    let json = serde_json::to_string(&public).unwrap();
    assert!(json.contains("image/png"));
    assert!(!json.contains("42,42,42"));
}

#[test]
fn public_inputs_reject_oversized_headers_before_reading_payloads() {
    let (mut c, root) = fixture();
    let input = submit(&mut c, root.id, "placeholder");
    c.execute_batch("DROP TRIGGER message_part_update").unwrap();
    // Invalid JSON proves the oversized body was not parsed before the budget check.
    c.execute(
        "UPDATE message_parts SET payload=?1 WHERE message_id=?2",
        params!["x".repeat(crate::MESSAGE_BYTES + 1), input.id.to_string()],
    )
    .unwrap();
    assert!(matches!(public_inputs(&c, root.session_id, vec![input.id]),
        Err(AshError::App(AppError::MessageTooLarge { message_id })) if message_id == input.id));
}

#[test]
fn public_overview_orders_multiple_receipts_before_final_text() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "start");
    let (_, execution) = claim(&mut c, root.id);
    let first = submit(&mut c, root.id, "first");
    let second = submit(&mut c, root.id, "second");
    promote_input(&mut c, root.id, first.id, execution.id).unwrap();
    promote_input(&mut c, root.id, second.id, execution.id).unwrap();
    let one = Part::new(PartBody::Received {
        input_ids: vec![first.id],
    });
    let two = Part::new(PartBody::Received {
        input_ids: vec![second.id],
    });
    let final_text = Part::text("answer");
    confirm(
        &mut c,
        execution.id,
        vec![
            one.clone(),
            Part::text("intermediate"),
            two.clone(),
            final_text.clone(),
        ],
        Usage::default(),
        &[
            Consumption {
                input: first.id,
                part: one.id,
            },
            Consumption {
                input: second.id,
                part: two.id,
            },
        ],
    )
    .unwrap();
    let view = public_message(&c, root.session_id, execution.id).unwrap();
    assert_eq!(view.overview.outside, vec![one.id, two.id, final_text.id]);
    assert_eq!(
        view.parts
            .iter()
            .map(|part| part.position)
            .collect::<Vec<_>>(),
        vec![0, 2, 3]
    );
    assert_eq!(
        view.overview
            .user_receipts
            .iter()
            .map(|receipt| receipt.position)
            .collect::<Vec<_>>(),
        vec![0, 2]
    );
}
