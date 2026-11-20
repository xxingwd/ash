//! Target image persistence regressions. Production codecs live with Turn/Item storage.
use super::{db, Store};
use ash_core::{
    Content, Input, InputMode, Item, ItemBody, ItemId, MessageContent, MessageSource, SessionId,
    ToolCallId, ToolOutput, ToolProgress, TurnCursor, TurnResult, Usage,
};

fn bytes(item: &Item) -> Vec<std::sync::Arc<[u8]>> {
    match &item.body {
        ItemBody::Message { content, .. } => content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Image { data, .. } => Some(data.clone()),
                _ => None,
            })
            .collect(),
        ItemBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => output
            .attachments
            .iter()
            .filter_map(|content| match content {
                Content::Image { data, .. } => Some(data.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

#[tokio::test]
async fn nested_images_survive_confirmation_reopen_copy_and_source_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = crate::tests::store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    store
        .send_mode(
            branch,
            ItemId::new(),
            Input::user("question"),
            None,
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, turn) = store
        .claim_authorized(branch, super::StartPermission::Resume)
        .await
        .unwrap()
        .unwrap();
    let image = |size, byte| Content::Image {
        media_type: "image/png".into(),
        data: vec![byte; size].into(),
    };
    let incoming = Input {
        content: vec![Content::Text("agent image".into()), image(4096, 8)],
    };
    let (received, _) = store
        .send_mode(
            branch,
            ItemId::new(),
            incoming,
            None,
            None,
            InputMode::Inject,
        )
        .await
        .unwrap();
    let tool = Item {
        id: ItemId::new(),
        session_id: session,
        turn_id: turn.id,
        position: 2,
        body: ItemBody::Tool {
            preview: Default::default(),
            call_id: ToolCallId::new(),
            name: "send_message".into(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Ok(ToolOutput {
                    attachments: vec![
                        Content::Text("attachment".into()),
                        image(3 * 1024 * 1024, 255),
                        image(1024, 7),
                    ],
                    ..Default::default()
                }),
            },
        },
        provider: None,
    };
    let invalid = super::transactions::Confirmation {
        expected_next_position: 1,
        items: vec![tool.clone()],
        consume: vec![],
        accept_initial: true,
        usage: Usage::default(),
    };
    assert!(store
        .confirm(turn.id, invalid, Default::default())
        .await
        .is_err());
    assert_eq!(store.items(turn.id).await.unwrap().len(), 1);
    assert_eq!(
        store.item(received.id).await.unwrap().turn_id,
        received.turn_id
    );
    store
        .confirm(
            turn.id,
            super::transactions::Confirmation {
                expected_next_position: 1,
                items: vec![tool.clone()],
                consume: vec![received.id],
                accept_initial: true,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    let tool_id = tool.id;
    store.call(move|c| {
        let (json,blob_bytes):(String,i64)=c.query_row("SELECT body,(SELECT sum(length(data)) FROM item_images WHERE item_id=items.id) FROM items WHERE id=?1",[tool_id.to_string()],|row|Ok((row.get(0)?,row.get(1)?))).map_err(db)?;
        assert!(json.len()<2048,"binary data must not enter JSON");
        assert_eq!(blob_bytes,3*1024*1024+1024);
        assert!(c.execute("UPDATE item_images SET data=X'00' WHERE item_id=?1",[tool_id.to_string()]).is_err());
        assert!(c.execute("INSERT INTO item_images(item_id,content_index,data) VALUES(?1,1,X'00')",[tool_id.to_string()]).is_err());
        Ok(())
    }).await.unwrap();
    let original_items = store.items(turn.id).await.unwrap();
    assert_eq!(original_items[2], tool);
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(store.items(turn.id).await.unwrap(), original_items);
    let revision = store.session(session).await.unwrap().revision;
    let fork = store
        .fork(
            session,
            ash_core::BranchId::new(),
            Some(TurnCursor::EndOfTurn { turn_id: turn.id }),
            revision,
        )
        .await
        .unwrap();
    assert_eq!(
        store.history(fork.id).await.unwrap(),
        store.history(branch).await.unwrap()
    );
    store
        .call(|c| {
            assert_eq!(
                c.query_row("SELECT count(*) FROM item_images", [], |row| row
                    .get::<_, i64>(0))
                    .map_err(db)?,
                3,
                "Fork shares canonical image blobs"
            );
            Ok(())
        })
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(session, copy).await.unwrap();
    let copy_branch = store.session(copy).await.unwrap().selected_branch_id;
    let copied = store.history(copy_branch).await.unwrap();
    let original = store.history(branch).await.unwrap();
    let image_bytes = |history: &[(ash_core::Turn, Vec<Item>)]| {
        history
            .iter()
            .flat_map(|(_, items)| items.iter().flat_map(bytes))
            .collect::<Vec<_>>()
    };
    assert_eq!(image_bytes(&copied), image_bytes(&original));
    store.delete_session(session).await.unwrap();
    assert_eq!(store.history(copy_branch).await.unwrap(), copied);
    store.delete_session(copy).await.unwrap();
    store
        .call(|c| {
            assert_eq!(
                c.query_row("SELECT count(*) FROM item_images", [], |row| row
                    .get::<_, i64>(0))
                    .map_err(db)?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[test]
fn missing_or_extra_image_blobs_fail_instead_of_returning_partial_content() {
    use rusqlite::Connection;
    let session = SessionId::new();
    let branch = ash_core::BranchId::new();
    let turn = ash_core::Turn {
        id: ash_core::TurnId::new(),
        session_id: session,
        branch_id: branch,
        created_at: "created".into(),
        state: ash_core::TurnState::Finished {
            execution: ash_core::TurnKind::Conversation,
            parent: None,
            started_at: "a".into(),
            finished_at: "b".into(),
            result: TurnResult::Yielded,
            usage: Usage::default(),
            consumed_through: None,
        },
    };
    let make = |body| Item {
        id: ItemId::new(),
        session_id: session,
        turn_id: turn.id,
        position: 0,
        body,
        provider: None,
    };
    for image in [true, false] {
        let mut c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let tx = c.transaction().unwrap();
        ash_migrate::initialize_schema(&tx).unwrap();
        tx.commit().unwrap();
        let item = make(if image {
            ItemBody::Message {
                source: MessageSource::Assistant,
                content: vec![MessageContent::Image {
                    media_type: "image/png".into(),
                    data: std::sync::Arc::from([1u8]),
                    alt: None,
                }],
                submission: None,
                reply_to: None,
            }
        } else {
            ItemBody::Reasoning {
                text: "text".into(),
                elapsed_seconds: 0,
            }
        });
        c.execute_batch("PRAGMA foreign_keys=OFF;").unwrap();
        c.execute(
            "INSERT INTO turns(id,session_id,branch_id,created_at,state) VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                turn.id.to_string(),
                session.to_string(),
                branch.to_string(),
                turn.created_at,
                super::encode(&turn.state).unwrap()
            ],
        )
        .unwrap();
        super::turns::insert_item(&c, &item).unwrap();
        if image {
            c.execute_batch("DROP TRIGGER item_images_retain;").unwrap();
            c.execute(
                "DELETE FROM item_images WHERE item_id=?1",
                [item.id.to_string()],
            )
            .unwrap();
        } else {
            c.execute(
                "INSERT INTO item_images(item_id,content_index,data) VALUES(?1,0,X'01')",
                [item.id.to_string()],
            )
            .unwrap();
        }
        assert!(super::turns::read_item(&c, item.id).is_err());
    }
}

#[tokio::test]
async fn schema_four_is_rejected_without_overwriting_existing_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ash.sqlite3");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('preserved'); PRAGMA user_version=4;").unwrap();
    drop(c);
    let error = Store::open(dir.path()).await.err().unwrap().to_string();
    assert!(
        error.contains("unsupported database schema 4; see MIGRATING.md"),
        "{error}"
    );
    let c = rusqlite::Connection::open(path).unwrap();
    assert_eq!(
        c.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap(),
        4
    );
    assert_eq!(
        c.query_row("SELECT value FROM original", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "preserved"
    );
}
