//! Combinations of branch history operations across independent session copies.
use super::*;
use crate::storage::{transactions::Confirmation, StartPermission};
use ash_core::{
    Content, InputMode, ItemSummary, MessageContent, MessageSource, ProviderData, TurnCursor,
};

async fn response(store: &Store, branch: BranchId, input: Input, tokens: u64) -> (ItemId, Turn) {
    let id = ItemId::new();
    store
        .send_mode(branch, id, input, None, None, InputMode::Followup)
        .await
        .unwrap();
    let (_, turn) = store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let answer = Item {
        id: ItemId::new(),
        session_id: turn.session_id,
        turn_id: turn.id,
        position: 1,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "answer".into(),
            }],
            submission: None,
            reply_to: None,
        },
        provider: Some(ProviderData {
            tools_hash: None,
            route: "p/m".into(),
            protocol: "openai".into(),
            model: "m".into(),
            data: serde_json::json!({"opaque": "original"}),
        }),
    };
    let usage = Usage {
        input_tokens: tokens,
        output_tokens: 1,
        generation_ms: 2,
    };
    store
        .confirm(
            turn.id,
            Confirmation {
                expected_next_position: 1,
                items: vec![answer],
                consume: vec![],
                accept_initial: true,
                usage,
            },
            Default::default(),
        )
        .await
        .unwrap();
    let turn = store
        .finish_execution(turn.id, TurnResult::Yielded, usage)
        .await
        .unwrap()
        .0;
    (id, turn)
}

#[tokio::test]
async fn repeated_edit_copy_extend_and_regenerate_preserve_original_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let original = store.session(session).await.unwrap().selected_branch_id;
    let (_, base) = response(&store, original, "base".into(), 3).await;
    let compact = store.compact(original, None).await.unwrap();
    let summary = Item {
        id: ItemId::new(),
        session_id: session,
        turn_id: compact.id,
        position: 0,
        body: ItemBody::Summary {
            progress: ItemSummary::Finished {
                text: "base summary".into(),
                covered: TurnCursor::EndOfTurn { turn_id: base.id },
                elapsed_seconds: 0,
            },
        },
        provider: None,
    };
    store
        .confirm(
            compact.id,
            Confirmation {
                expected_next_position: 0,
                items: vec![summary],
                consume: vec![],
                accept_initial: false,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(compact.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    let initial = ItemId::new();
    store
        .send_mode(
            original,
            initial,
            "earlier initial".into(),
            None,
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, running) = store
        .claim_authorized(original, StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let earlier = ItemId::new();
    store
        .send_mode(
            original,
            earlier,
            "earlier steer".into(),
            None,
            None,
            InputMode::Steer,
        )
        .await
        .unwrap();
    let measured = Usage {
        input_tokens: 7,
        output_tokens: 1,
        generation_ms: 2,
    };
    store
        .confirm(
            running.id,
            Confirmation {
                expected_next_position: 1,
                items: vec![],
                consume: vec![earlier],
                accept_initial: true,
                usage: measured,
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(running.id, TurnResult::Yielded, measured)
        .await
        .unwrap();
    assert_eq!(store.item(earlier).await.unwrap().turn_id, running.id);
    let (later, _) = response(&store, original, "later".into(), 11).await;
    let facts = store.history(original).await.unwrap();
    let mut canonical = Vec::new();
    for (turn, _) in &facts {
        canonical.push((
            store.turn(turn.id).await.unwrap(),
            store.items(turn.id).await.unwrap(),
        ));
    }
    assert!(canonical
        .iter()
        .flat_map(|(_, items)| items)
        .any(|item| item.provider.is_some()));
    let usage = store.usage(session).await.unwrap();
    let first = BranchId::new();
    store
        .edit(later, first, store.session(session).await.unwrap().revision)
        .await
        .unwrap();
    response(&store, first, "first edit".into(), 13).await;
    let second = BranchId::new();
    store
        .edit(
            earlier,
            second,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let source_goal = store
        .update_goal(
            session,
            0,
            crate::goals::GoalAction::Create {
                content: "original goal".into(),
            },
            None,
        )
        .await
        .unwrap();
    let copy = SessionId::new();
    store.copy_session(session, copy).await.unwrap();
    assert!(store.goal(copy).await.unwrap().goal.is_none());
    assert_eq!(store.goal(session).await.unwrap(), source_goal);
    let copied_branch = store.session(copy).await.unwrap().selected_branch_id;
    let copied_history = store.history(copied_branch).await.unwrap();
    assert_eq!(
        copied_history.last().unwrap().1.len(),
        1,
        "only the partial execution prefix is visible"
    );
    let partial_id = copied_history.last().unwrap().0.id;
    let copied_usage = store.usage(copy).await.unwrap();
    assert_eq!(copied_usage, store.usage(session).await.unwrap());
    let context = load_context(&store, copied_branch, None, "p/m", "openai", "m", 8000)
        .await
        .unwrap()
        .model;
    assert_eq!(context.summary(), Some("base summary"));
    let (_, extension) = response(&store, copied_branch, "extension".into(), 17).await;
    let regenerated = BranchId::new();
    store
        .regenerate(
            extension.id,
            regenerated,
            ItemId::new(),
            store.session(copy).await.unwrap().revision,
        )
        .await
        .unwrap();
    let (_, replay) = store
        .claim_authorized(regenerated, StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(replay.id, extension.id);
    store
        .finish_execution(replay.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    assert_eq!(store.history(original).await.unwrap(), facts);
    assert_eq!(
        store.usage(session).await.unwrap().input_tokens,
        usage.input_tokens + 13
    );
    for (turn, items) in &canonical {
        assert_eq!(store.turn(turn.id).await.unwrap(), *turn);
        assert_eq!(store.items(turn.id).await.unwrap(), *items);
    }
    assert_eq!(
        store.usage(copy).await.unwrap(),
        Usage {
            input_tokens: copied_usage.input_tokens + 17,
            output_tokens: copied_usage.output_tokens + 1,
            generation_ms: copied_usage.generation_ms + 2
        }
    );
    store.close().await.unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let snapshot = latest_history(&app, copy).await;
    let partial = snapshot
        .turns
        .iter()
        .find(|turn| turn.id == partial_id)
        .unwrap();
    assert!(!partial.has_output);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn copied_root_and_named_child_keep_independent_images_after_tree_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let root = store_root(&store, dir.path()).await;
    let unrelated = store_root(&store, dir.path()).await;
    let mut child = store.session(root).await.unwrap();
    child.id = SessionId::new();
    child.selected_branch_id = BranchId::new();
    child.parent_id = Some(root);
    child.name = "named child".into();
    let child_id = child.id;
    store.create_session(child).await.unwrap();
    let mut other_child = store.session(unrelated).await.unwrap();
    other_child.id = SessionId::new();
    other_child.selected_branch_id = BranchId::new();
    other_child.parent_id = Some(unrelated);
    other_child.name = "unrelated named child".into();
    let other_child_id = other_child.id;
    store.create_session(other_child).await.unwrap();
    let other_goal = store
        .update_goal(
            unrelated,
            0,
            crate::goals::GoalAction::Create {
                content: "unrelated goal".into(),
            },
            None,
        )
        .await
        .unwrap();
    let image = Input {
        content: vec![
            Content::Text("image".into()),
            Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3, 255].into(),
            },
        ],
    };
    let mut originals = Vec::new();
    let mut copies = Vec::new();
    for session in [root, child_id] {
        let branch = store.session(session).await.unwrap().selected_branch_id;
        let (input, turn) = response(&store, branch, image.clone(), 5).await;
        let sibling = BranchId::new();
        store
            .fork(
                session,
                sibling,
                Some(TurnCursor::EndOfTurn { turn_id: turn.id }),
                store.session(session).await.unwrap().revision,
            )
            .await
            .unwrap();
        let original = store.history(branch).await.unwrap();
        let sibling_history = store.history(sibling).await.unwrap();
        let raw = store.items(turn.id).await.unwrap();
        assert!(raw.iter().any(|item| item.provider.is_some()));
        let mut expected_sibling = original.clone();
        for (_, items) in &mut expected_sibling {
            for item in items {
                item.provider = None;
            }
        }
        assert_eq!(sibling_history, expected_sibling);
        let copy = SessionId::new();
        store.copy_session(session, copy).await.unwrap();
        let copied = store.session(copy).await.unwrap();
        assert!(store.goal(copy).await.unwrap().goal.is_none());
        assert_eq!(copied.parent_id, None);
        assert_eq!(copied.root_id, copy);
        let history = store.history(copied.selected_branch_id).await.unwrap();
        assert_eq!(history.len(), original.len());
        assert_ne!(history[0].0.id, original[0].0.id);
        assert_eq!(store.items(turn.id).await.unwrap(), raw);
        for (new, old) in history[0].1.iter().zip(&raw) {
            assert_eq!(store.item(new.id).await.unwrap().provider, None);
            assert_ne!(new.id, old.id);
            match (&new.body, &old.body) {
                (
                    ItemBody::Message {
                        source: new_source,
                        content: new_content,
                        submission: new_submission,
                        ..
                    },
                    ItemBody::Message {
                        source: old_source,
                        content: old_content,
                        submission: old_submission,
                        ..
                    },
                ) => {
                    assert_eq!(new_source, old_source);
                    assert_eq!(new_content, old_content);
                    assert_eq!(
                        new_submission.as_ref().map(|s| s.original_mode),
                        old_submission.as_ref().map(|s| s.original_mode)
                    );
                }
                _ => panic!("expected copied messages"),
            }
            assert_eq!(new.provider, None);
        }
        let mut copied_raw = Vec::new();
        for item in &history[0].1 {
            copied_raw.push(store.item(item.id).await.unwrap());
        }
        originals.push((input, turn.id, branch, sibling));
        copies.push((copied.selected_branch_id, history, copied_raw));
    }
    store.delete_session(root).await.unwrap();
    for (input, turn, branch, sibling) in originals {
        assert!(matches!(
            store.item(input).await,
            Err(AshError::App(AppError::NotFound))
        ));
        store
            .call(move |c| {
                let count: i64 = c
                    .query_row(
                        "SELECT count(*) FROM item_images WHERE item_id=?1",
                        [input.to_string()],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(count, 0);
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            store.turn(turn).await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            store.branch(branch).await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            store.branch(sibling).await,
            Err(AshError::App(AppError::NotFound))
        ));
    }
    for (branch, history, copied_raw) in copies {
        assert_eq!(store.history(branch).await.unwrap(), history);
        for item in copied_raw {
            assert_eq!(*store.item(item.id).await.unwrap(), *item);
        }
    }
    assert_eq!(store.goal(unrelated).await.unwrap(), other_goal);
    assert!(store.session(unrelated).await.is_ok());
    assert_eq!(
        store.session(other_child_id).await.unwrap().parent_id,
        Some(unrelated)
    );
    assert!(matches!(
        store.session(child_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    store.close().await.unwrap();
}
