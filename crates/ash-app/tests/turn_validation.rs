//! Public target transactions: failed validation must not leave partial facts.
use ash_app::{
    turns::{self, Admission, Confirmation, SubmissionRequest},
    Project, Session,
};
use ash_core::{
    BranchId, Content, Input, InputMode, Item, ItemBody, ItemId, ItemSummary, MessageContent,
    MessageSource, ProjectId, SessionId, ToolCallId, ToolOutput, ToolProgress, Turn, TurnCursor,
    TurnId, TurnResult, Usage,
};
use rusqlite::{types::Value, Connection};

const START: &str = "2026-11-17T00:00:00Z";
const END: &str = "2026-11-17T00:00:01Z";
fn foundation(directory: std::path::PathBuf) -> (Project, Session) {
    let project = Project {
        id: ProjectId::new(),
        directory,
        name: None,
        archived: false,
    };
    let id = SessionId::new();
    let session = Session {
        id,
        project_id: project.id,
        parent_id: None,
        root_id: id,
        selected_branch_id: BranchId::new(),
        name: "fixture".into(),
        title: None,
        config: ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture"), None, None),
        archived: false,
        revision: 1,
        origin: None,
        created_at: START.into(),
        updated_at: START.into(),
    };
    (project, session)
}
fn database() -> (Connection, Session) {
    let mut c = Connection::open_in_memory().unwrap();
    let (project, session) = foundation("/target-transaction-fixture".into());
    turns::initialize(&mut c, &project, &session).unwrap();
    (c, session)
}
fn submit(c: &mut Connection, session: &Session, mode: InputMode) -> Item {
    turns::submit(
        c,
        &SubmissionRequest {
            branch_id: session.selected_branch_id,
            item_id: ItemId::new(),
            turn_id: TurnId::new(),
            input: Input::user("accepted input"),
            source: MessageSource::User,
            mode,
            reply_to: None,
            created_at: START.into(),
        },
    )
    .unwrap()
}
fn admit(c: &mut Connection, session: &Session) -> Turn {
    submit(c, session, InputMode::Followup);
    turns::admit(c, session.selected_branch_id, Admission::Queued, START)
        .unwrap()
        .unwrap()
}
fn output(turn: &Turn, position: u64, body: ItemBody) -> Item {
    Item {
        id: ItemId::new(),
        session_id: turn.session_id,
        turn_id: turn.id,
        position,
        body,
        provider: None,
    }
}
fn text() -> ItemBody {
    ItemBody::Message {
        source: MessageSource::Assistant,
        content: vec![MessageContent::Text {
            text: "confirmed prefix".into(),
        }],
        submission: None,
        reply_to: None,
    }
}
fn summary(cursor: TurnCursor) -> ItemBody {
    ItemBody::Summary {
        progress: ItemSummary::Finished {
            text: "summary".into(),
            covered: cursor,
            elapsed_seconds: 1,
        },
    }
}
fn confirmation(next: u64, items: Vec<Item>) -> Confirmation {
    Confirmation {
        expected_next_position: next,
        items,
        consume: vec![],
        accept_initial: false,
        usage: Usage::default(),
    }
}
fn facts(c: &Connection) -> Vec<(String, Vec<Vec<Value>>)> {
    let mut statement = c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let mut snapshot = vec![];
    for name in names.into_iter().chain(["sqlite_master".into()]) {
        let mut statement = c
            .prepare(&format!("SELECT * FROM {name} ORDER BY rowid"))
            .unwrap();
        let width = statement.column_count();
        let rows = statement
            .query_map([], |row| {
                (0..width)
                    .map(|index| row.get(index))
                    .collect::<rusqlite::Result<Vec<Value>>>()
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        snapshot.push((name, rows));
    }
    snapshot.push((
        "user_version".into(),
        vec![vec![Value::Integer(
            c.pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap(),
        )]],
    ));
    snapshot
}

#[cfg(unix)]
#[test]
fn failed_non_utf8_foundation_rolls_back_schema_and_all_initial_rows() {
    use std::os::unix::ffi::OsStringExt;
    let mut c = Connection::open_in_memory().unwrap();
    let (project, session) = foundation(std::ffi::OsString::from_vec(vec![b'/', 0xff]).into());
    let before = facts(&c);
    assert!(turns::initialize(&mut c, &project, &session).is_err());
    assert_eq!(facts(&c), before);
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(c.is_autocommit());
}

#[test]
fn initialization_rejects_invalid_root_session_without_creating_schema() {
    for invalid in 0..5 {
        let mut c = Connection::open_in_memory().unwrap();
        let (mut project, mut session) = foundation("/root-fixture".into());
        match invalid {
            0 => session.project_id = ProjectId::new(),
            1 => session.parent_id = Some(SessionId::new()),
            2 => session.root_id = SessionId::new(),
            3 => session.archived = true,
            4 => project.archived = true,
            _ => unreachable!(),
        }
        let before = facts(&c);
        assert!(turns::initialize(&mut c, &project, &session).is_err());
        assert_eq!(facts(&c), before);
        assert!(c.is_autocommit());
    }
}

#[test]
fn initialization_rolls_back_schema_when_revision_cannot_fit_in_sqlite() {
    let mut c = Connection::open_in_memory().unwrap();
    let (project, mut session) = foundation("/root-fixture".into());
    session.revision = u64::MAX;
    let before = facts(&c);
    assert!(turns::initialize(&mut c, &project, &session).is_err());
    assert_eq!(facts(&c), before);
    assert!(c.is_autocommit());
}

#[test]
fn initialization_rejects_occupied_databases_without_touching_existing_data_or_version() {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE existing(value TEXT); INSERT INTO existing VALUES('keep this row'); PRAGMA user_version=73;").unwrap();
    let (project, session) = foundation("/unused-fixture".into());
    let before = facts(&c);
    assert!(turns::initialize(&mut c, &project, &session).is_err());
    assert_eq!(facts(&c), before);
    assert!(c.is_autocommit());
}

#[test]
fn summaries_only_cover_earlier_items_or_a_fixed_finished_parent() {
    let (mut c, session) = database();
    let parent = admit(&mut c, &session);
    let before = output(&parent, 1, text());
    let legitimate = output(
        &parent,
        2,
        summary(TurnCursor::ThroughItem {
            turn_id: parent.id,
            item_id: before.id,
        }),
    );
    turns::confirm(
        &mut c,
        parent.id,
        &confirmation(1, vec![before.clone(), legitimate]),
    )
    .unwrap();
    for cursor in [
        TurnCursor::EndOfTurn { turn_id: parent.id },
        TurnCursor::ThroughItem {
            turn_id: parent.id,
            item_id: ItemId::new(),
        },
        TurnCursor::EndOfTurn {
            turn_id: TurnId::new(),
        },
    ] {
        let snapshot = facts(&c);
        assert!(turns::confirm(
            &mut c,
            parent.id,
            &confirmation(3, vec![output(&parent, 3, summary(cursor))])
        )
        .is_err());
        assert_eq!(facts(&c), snapshot);
    }
    let future = output(&parent, 4, text());
    let bad = output(
        &parent,
        3,
        summary(TurnCursor::ThroughItem {
            turn_id: parent.id,
            item_id: future.id,
        }),
    );
    let snapshot = facts(&c);
    assert!(turns::confirm(&mut c, parent.id, &confirmation(3, vec![bad, future])).is_err());
    assert_eq!(facts(&c), snapshot);
    turns::finish(
        &mut c,
        parent.id,
        TurnResult::Cancelled,
        Usage::default(),
        END,
    )
    .unwrap();
    let next = admit(&mut c, &session);
    let legitimate = output(
        &next,
        1,
        summary(TurnCursor::EndOfTurn { turn_id: parent.id }),
    );
    turns::confirm(&mut c, next.id, &confirmation(1, vec![legitimate.clone()])).unwrap();
    assert_eq!(turns::get_item(&c, legitimate.id).unwrap(), legitimate);
    let mut foreign = output(
        &next,
        2,
        summary(TurnCursor::ThroughItem {
            turn_id: parent.id,
            item_id: before.id,
        }),
    );
    foreign.session_id = SessionId::new();
    let snapshot = facts(&c);
    assert!(turns::confirm(&mut c, next.id, &confirmation(2, vec![foreign])).is_err());
    assert_eq!(facts(&c), snapshot);
}

#[test]
fn invalid_output_and_tool_images_roll_back_input_moves_usage_and_checkpoint() {
    let (mut c, session) = database();
    let running = admit(&mut c, &session);
    let extra = submit(&mut c, &session, InputMode::Steer);
    for tool_attachment in [false, true] {
        let invalid_image = Content::Image {
            media_type: "not-an-image-type".into(),
            data: Vec::<u8>::new().into(),
        };
        let body = if tool_attachment {
            ItemBody::Tool {
                call_id: ToolCallId::new(),
                name: "attachment fixture".into(),
                preview: Box::default(),
                progress: ToolProgress::Finished {
                    input: serde_json::json!({}),
                    result: Ok(ToolOutput::with_attachments("result", vec![invalid_image])),
                },
            }
        } else {
            ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Image {
                    media_type: "image/png".into(),
                    data: Vec::<u8>::new().into(),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            }
        };
        let candidate = output(&running, 3, body);
        let prefix = output(&running, 2, text());
        let snapshot = facts(&c);
        assert!(turns::confirm(
            &mut c,
            running.id,
            &Confirmation {
                expected_next_position: 1,
                items: vec![prefix, candidate],
                consume: vec![extra.id],
                accept_initial: true,
                usage: Usage {
                    input_tokens: 9,
                    output_tokens: 4,
                    generation_ms: 2
                },
            }
        )
        .is_err());
        assert_eq!(
            facts(&c),
            snapshot,
            "the entire batch, including earlier inserts and input movement, must roll back"
        );
        assert_eq!(turns::get_turn(&c, running.id).unwrap(), running);
        assert_eq!(turns::get_item(&c, extra.id).unwrap(), extra);
        assert_eq!(
            turns::pending(&c, session.selected_branch_id)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(turns::items(&c, running.id).unwrap().len(), 1);
    }
}

#[test]
fn sqlite_failure_during_confirmation_rolls_back_consumption_checkpoint_usage_and_blobs() {
    let (mut c, session) = database();
    let turn = admit(&mut c, &session);
    let initial = turns::items(&c, turn.id).unwrap()[0].id;
    let previous_usage = Usage {
        input_tokens: 4,
        output_tokens: 2,
        generation_ms: 1,
    };
    let mut baseline = output(&turn, 1, text());
    baseline.provider = Some(ash_core::ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "fixture".into(),
        model: "model".into(),
        data: serde_json::json!({"token":"original"}),
    });
    turns::confirm(
        &mut c,
        turn.id,
        &Confirmation {
            expected_next_position: 1,
            items: vec![baseline],
            consume: vec![],
            accept_initial: true,
            usage: previous_usage,
        },
    )
    .unwrap();
    let request = SubmissionRequest {
        branch_id: session.selected_branch_id,
        item_id: ItemId::new(),
        turn_id: TurnId::new(),
        input: Input {
            content: vec![Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3, 4].into(),
            }],
        },
        source: MessageSource::User,
        mode: InputMode::Steer,
        reply_to: None,
        created_at: START.into(),
    };
    let pending = turns::submit(&mut c, &request).unwrap();
    let mut new_output = output(&turn, 3, text());
    new_output.provider = Some(ash_core::ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "fixture".into(),
        model: "model".into(),
        data: serde_json::json!({"token":"new"}),
    });
    let batch = Confirmation {
        expected_next_position: 2,
        items: vec![new_output],
        consume: vec![pending.id],
        accept_initial: false,
        usage: Usage {
            input_tokens: 8,
            output_tokens: 5,
            generation_ms: 3,
        },
    };
    c.execute_batch("CREATE TRIGGER fail_confirm_output BEFORE INSERT ON items WHEN NEW.kind='message' AND json_extract(NEW.body,'$.source.kind')='assistant' BEGIN SELECT RAISE(ABORT,'injected output failure'); END;").unwrap();
    let before = facts(&c);
    assert!(turns::confirm(&mut c, turn.id, &batch).is_err());
    assert_eq!(facts(&c), before);
    assert_eq!(turns::get_item(&c, pending.id).unwrap(), pending);
    assert!(
        matches!(turns::get_turn(&c,request.turn_id).unwrap().state,ash_core::TurnState::Pending {first_item} if first_item==pending.id)
    );
    assert!(
        matches!(turns::get_turn(&c,turn.id).unwrap().state,ash_core::TurnState::Running {consumed_through:Some(id),usage,..} if id==initial && usage==previous_usage)
    );
    c.execute_batch("DROP TRIGGER fail_confirm_output;")
        .unwrap();
    turns::confirm(&mut c, turn.id, &batch).unwrap();
    let committed = facts(&c);
    assert!(turns::confirm(&mut c, turn.id, &batch).is_err());
    assert_eq!(facts(&c), committed);
    assert_eq!(turns::get_item(&c, pending.id).unwrap().turn_id, turn.id);
    assert_eq!(turns::get_item(&c, pending.id).unwrap().body, pending.body);
}

#[test]
fn confirmed_tool_input_result_provider_and_owner_are_immutable() {
    let (mut c, session) = database();
    let turn = admit(&mut c, &session);
    let mut tool = output(
        &turn,
        1,
        ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: "fixture".into(),
            preview: Box::default(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({"command":"read"}),
                result: Ok(ToolOutput::from("result".to_owned())),
            },
        },
    );
    tool.provider = Some(ash_core::ProviderData {
        tools_hash: None,
        route: "route".into(),
        protocol: "fixture".into(),
        model: "model".into(),
        data: serde_json::json!({"token":"signature"}),
    });
    turns::confirm(
        &mut c,
        turn.id,
        &Confirmation {
            expected_next_position: 1,
            items: vec![tool.clone()],
            consume: vec![],
            accept_initial: true,
            usage: Usage::default(),
        },
    )
    .unwrap();
    let other = submit(&mut c, &session, InputMode::Steer);
    let mut replacement = tool.clone();
    replacement.position = 2;
    let before = facts(&c);
    assert!(turns::confirm(&mut c, turn.id, &confirmation(2, vec![replacement])).is_err());
    for sql in [
        "UPDATE items SET body=json_set(body,'$.name','changed') WHERE id=?1",
        "UPDATE items SET body=json_set(body,'$.progress.input.command','write') WHERE id=?1",
        "UPDATE items SET body=json_set(body,'$.progress.result.Ok.text','changed') WHERE id=?1",
        "UPDATE items SET provider=NULL WHERE id=?1",
        "UPDATE items SET position=9 WHERE id=?1",
        "UPDATE items SET turn_id=?2 WHERE id=?1",
    ] {
        let result = if sql.contains("?2") {
            c.execute(
                sql,
                rusqlite::params![tool.id.to_string(), other.turn_id.to_string()],
            )
        } else {
            c.execute(sql, rusqlite::params![tool.id.to_string()])
        };
        assert!(result.is_err(), "{sql}");
        assert_eq!(facts(&c), before);
    }
    assert_eq!(turns::get_item(&c, tool.id).unwrap(), tool);
}
