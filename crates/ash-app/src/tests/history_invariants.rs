//! History invariants retained across the Message/Part to Turn/Item cutover.
use super::*;
use crate::storage::{transactions::Confirmation, StartPermission};
use ash_core::{
    Content, InputMode, ItemSummary, MessageContent, MessageSource, ProviderData, TurnCursor,
    TurnHead, TurnKind, TurnState,
};

async fn submit(store: &Store, branch: BranchId, id: ItemId, input: Input) {
    store
        .send_mode(branch, id, input, None, None, InputMode::Followup)
        .await
        .unwrap();
}

async fn claim(store: &Store, branch: BranchId) -> Turn {
    store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .unwrap()
        .1
}

async fn confirm(store: &Store, turn: &Turn, items: Vec<Item>, usage: Usage, accept_initial: bool) {
    let next = store.items(turn.id).await.unwrap().len() as u64;
    store
        .confirm(
            turn.id,
            Confirmation {
                expected_next_position: next,
                items,
                consume: vec![],
                accept_initial,
                usage,
            },
            Default::default(),
        )
        .await
        .unwrap();
}

fn text(turn: &Turn, position: u64, value: &str, provider: Option<ProviderData>) -> Item {
    Item {
        id: ItemId::new(),
        session_id: turn.session_id,
        turn_id: turn.id,
        position,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text { text: value.into() }],
            submission: None,
            reply_to: None,
        },
        provider,
    }
}

fn summary_item(turn: &Turn, position: u64, progress: ItemSummary) -> Item {
    Item {
        id: ItemId::new(),
        session_id: turn.session_id,
        turn_id: turn.id,
        position,
        body: ItemBody::Summary { progress },
        provider: None,
    }
}

fn provider(tag: &str) -> ProviderData {
    ProviderData {
        tools_hash: None,
        route: "p/m".into(),
        protocol: "openai".into(),
        model: "m".into(),
        data: serde_json::json!({"token": tag}),
    }
}

async fn fixture() -> (tempfile::TempDir, Store, SessionId, BranchId) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    (dir, store, session, branch)
}

#[tokio::test]
async fn regeneration_identity_collision_rolls_back_branch_and_selection() {
    let (_dir, store, session, branch) = fixture().await;
    let (original_input, turn) = stored_response(&store, session, "original").await;
    let before = store.session(session).await.unwrap();
    let branches = store.branches(session).await.unwrap();
    let attempt = BranchId::new();
    assert!(store
        .regenerate(turn.id, attempt, original_input, before.revision)
        .await
        .is_err());
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        branch
    );
    assert_eq!(
        store.session(session).await.unwrap().revision,
        before.revision
    );
    assert_eq!(store.branches(session).await.unwrap(), branches);
    assert!(matches!(
        store.branch(attempt).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert_eq!(store.item(original_input).await.unwrap().turn_id, turn.id);
    store.close().await.unwrap();
}

#[tokio::test]
async fn branch_action_replays_preserve_selection_head_and_queue() {
    let (_dir, store, session, original) = fixture().await;
    let (input, turn) = stored_response(&store, session, "original").await;
    let cursor = Some(TurnCursor::EndOfTurn { turn_id: turn.id });
    let fork = BranchId::new();
    let fork_revision = store.session(session).await.unwrap().revision;
    store
        .fork(session, fork, cursor, fork_revision)
        .await
        .unwrap();
    let (_, fork_turn) = stored_response(&store, session, "fork suffix").await;
    let fork_head = store.branch(fork).await.unwrap().head;
    assert_eq!(
        fork_head,
        Some(TurnHead::Fixed {
            cursor: TurnCursor::EndOfTurn {
                turn_id: fork_turn.id
            }
        })
    );
    store
        .select_branch(
            session,
            original,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let before = store.session(session).await.unwrap();
    assert_eq!(
        store
            .fork(session, fork, cursor, fork_revision)
            .await
            .unwrap()
            .head,
        fork_head
    );
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        original
    );
    assert_eq!(
        store.session(session).await.unwrap().revision,
        before.revision
    );
    let edit = BranchId::new();
    let edit_revision = store.session(session).await.unwrap().revision;
    let (_, draft) = store.edit(input, edit, edit_revision).await.unwrap();
    assert_eq!(draft.text(), "original");
    store
        .select_branch(
            session,
            original,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let before = store.session(session).await.unwrap();
    let (replayed, draft) = store.edit(input, edit, edit_revision).await.unwrap();
    assert_eq!(draft.text(), "original");
    assert!(store.inbox(edit).await.unwrap().is_empty());
    assert_eq!(replayed.head, None);
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        original
    );
    assert_eq!(
        store.session(session).await.unwrap().revision,
        before.revision
    );
    let regenerated = BranchId::new();
    let new_input = ItemId::new();
    let regen_revision = store.session(session).await.unwrap().revision;
    let (_, submitted, fresh) = store
        .regenerate(turn.id, regenerated, new_input, regen_revision)
        .await
        .unwrap();
    assert!(fresh);
    assert_eq!(submitted.id, new_input);
    store
        .select_branch(
            session,
            original,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let before = store.session(session).await.unwrap();
    let (_, retry, fresh) = store
        .regenerate(turn.id, regenerated, new_input, regen_revision)
        .await
        .unwrap();
    assert!(!fresh);
    assert_eq!(retry, submitted);
    assert_eq!(store.inbox(regenerated).await.unwrap().len(), 1);
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        original
    );
    assert_eq!(
        store.session(session).await.unwrap().revision,
        before.revision
    );
    assert!(store
        .edit(input, regenerated, before.revision)
        .await
        .is_err());
    store.close().await.unwrap();
}

#[tokio::test]
async fn stale_sibling_and_active_branch_requests_leave_selection_unchanged() {
    let (_dir, store, session, original) = fixture().await;
    let (_, shared) = stored_response(&store, session, "shared").await;
    let (_, tail) = stored_response(&store, session, "old suffix").await;
    let fork = BranchId::new();
    store
        .fork(
            session,
            fork,
            Some(TurnCursor::EndOfTurn { turn_id: shared.id }),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let current = store.session(session).await.unwrap();
    assert!(store
        .fork(
            session,
            BranchId::new(),
            Some(TurnCursor::EndOfTurn { turn_id: tail.id }),
            current.revision
        )
        .await
        .is_err());
    assert!(store
        .fork(session, BranchId::new(), None, current.revision - 1)
        .await
        .is_err());
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        fork
    );
    let input = ItemId::new();
    submit(&store, fork, input, "active".into()).await;
    let turn = claim(&store, fork).await;
    let revision = store.session(session).await.unwrap().revision;
    assert!(matches!(
        store.fork(session, BranchId::new(), None, revision).await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        store.select_branch(session, original, revision).await,
        Err(AshError::App(AppError::Busy))
    ));
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        fork
    );
    assert!(matches!(
        store.turn(turn.id).await.unwrap().state,
        TurnState::Running { .. }
    ));
    store
        .finish_execution(turn.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn failed_and_cancelled_summaries_preserve_history_and_provider() {
    for (progress, result) in [
        (
            ItemSummary::Failed {
                elapsed_seconds: 2,
                error: "model failed".into(),
            },
            TurnResult::Failed("model failed".into()),
        ),
        (
            ItemSummary::Cancelled { elapsed_seconds: 2 },
            TurnResult::Cancelled,
        ),
    ] {
        let (_dir, store, session, branch) = fixture().await;
        submit(&store, branch, ItemId::new(), "question".into()).await;
        let turn = claim(&store, branch).await;
        let answer = text(&turn, 1, "keep this answer", Some(provider("keep")));
        confirm(&store, &turn, vec![answer.clone()], Usage::default(), true).await;
        store
            .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
            .await
            .unwrap();
        let before = load_context(&store, branch, None, "p/m", "openai", "m", 8000)
            .await
            .unwrap()
            .model;
        let compact = store.compact(branch, None).await.unwrap();
        let failed = summary_item(&compact, 0, progress);
        confirm(
            &store,
            &compact,
            vec![failed.clone()],
            Usage::default(),
            false,
        )
        .await;
        store
            .finish_execution(compact.id, result, Usage::default())
            .await
            .unwrap();
        let after = load_context(&store, branch, None, "p/m", "openai", "m", 8000)
            .await
            .unwrap()
            .model;
        assert_eq!(after.history(), before.history());
        assert_eq!(after.summary(), before.summary());
        let path = store.context(branch, None).await.unwrap();
        assert_eq!(path.len(), 2);
        assert_eq!(path[0].1[1], answer);
        assert_eq!(path[1].1, vec![failed]);
        assert_eq!(
            store.item(answer.id).await.unwrap().provider,
            answer.provider
        );
        assert_eq!(
            store.session(session).await.unwrap().selected_branch_id,
            branch
        );
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn summaries_reject_sibling_coverage_and_accept_exact_ancestor() {
    let (_dir, store, session, original) = fixture().await;
    let (shared_input, shared) = stored_response(&store, session, "shared").await;
    let (_, sibling) = stored_response(&store, session, "sibling").await;
    let branch = BranchId::new();
    store
        .fork(
            session,
            branch,
            Some(TurnCursor::ThroughItem {
                turn_id: shared.id,
                item_id: shared_input,
            }),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    submit(&store, branch, ItemId::new(), "new".into()).await;
    let current = claim(&store, branch).await;
    let bad = summary_item(
        &current,
        1,
        ItemSummary::Finished {
            text: "wrong branch".into(),
            covered: TurnCursor::EndOfTurn {
                turn_id: sibling.id,
            },
            elapsed_seconds: 0,
        },
    );
    let batch = |item| Confirmation {
        expected_next_position: 1,
        items: vec![item],
        consume: vec![],
        accept_initial: true,
        usage: Usage::default(),
    };
    assert!(store
        .confirm(current.id, batch(bad), Default::default())
        .await
        .is_err());
    assert_eq!(store.items(current.id).await.unwrap().len(), 1);
    assert!(matches!(
        store.turn(current.id).await.unwrap().state,
        TurnState::Running {
            consumed_through: None,
            ..
        }
    ));
    let beyond_fork = summary_item(
        &current,
        1,
        ItemSummary::Finished {
            text: "past the selected prefix".into(),
            covered: TurnCursor::EndOfTurn { turn_id: shared.id },
            elapsed_seconds: 0,
        },
    );
    assert!(store
        .confirm(current.id, batch(beyond_fork), Default::default())
        .await
        .is_err());
    let good = summary_item(
        &current,
        1,
        ItemSummary::Finished {
            text: "prefix summary".into(),
            covered: TurnCursor::ThroughItem {
                turn_id: shared.id,
                item_id: shared_input,
            },
            elapsed_seconds: 0,
        },
    );
    store
        .confirm(current.id, batch(good.clone()), Default::default())
        .await
        .unwrap();
    let history = store.context(branch, Some(current.id)).await.unwrap();
    assert_eq!(
        history.iter().map(|(turn, _)| turn.id).collect::<Vec<_>>(),
        [shared.id, current.id]
    );
    assert_eq!(history.last().unwrap().1.last(), Some(&good));
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        branch
    );
    assert_eq!(
        store.branch(original).await.unwrap().head,
        Some(TurnHead::Fixed {
            cursor: TurnCursor::EndOfTurn {
                turn_id: sibling.id
            }
        })
    );
    store
        .finish_execution(current.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn recovery_preserves_image_provider_usage_and_pending_input_without_replaying() {
    let (dir, store, session, branch) = fixture().await;
    let bytes: Arc<[u8]> = vec![0, 1, 255, 42].into();
    let input = ItemId::new();
    submit(
        &store,
        branch,
        input,
        Input {
            content: vec![
                Content::Text("image".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: bytes.clone(),
                },
            ],
        },
    )
    .await;
    let turn = claim(&store, branch).await;
    let answer = text(&turn, 1, "partial", Some(provider("private")));
    let usage = Usage {
        input_tokens: 3,
        output_tokens: 4,
        generation_ms: 5,
    };
    confirm(&store, &turn, vec![answer.clone()], usage, true).await;
    let queued = ItemId::new();
    submit(&store, branch, queued, "next".into()).await;
    store.close().await.unwrap();
    let reopened = Store::open(dir.path()).await.unwrap();
    let recovered = reopened.turn(turn.id).await.unwrap();
    assert!(
        matches!(recovered.state, TurnState::Finished { execution: TurnKind::Conversation, result: TurnResult::Interrupted, usage: actual, consumed_through: Some(first), .. } if actual == usage && first == input)
    );
    assert_eq!(*reopened.item(answer.id).await.unwrap(), answer);
    let original = reopened.item(input).await.unwrap();
    assert!(
        matches!(&original.body, ItemBody::Message { content, .. } if content == &vec![MessageContent::Text { text: "image".into() }, MessageContent::Image { media_type: "image/png".into(), data: bytes.clone(), alt: None }])
    );
    assert_eq!(
        reopened
            .inbox(branch)
            .await
            .unwrap()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        [queued]
    );
    assert!(
        matches!(reopened.turn(reopened.item(queued).await.unwrap().turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == queued)
    );
    assert_eq!(
        reopened.session(session).await.unwrap().selected_branch_id,
        branch
    );
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn summary_and_fork_filter_provider_continuations_without_mutating_canonical_items() {
    let (_dir, store, session, branch) = fixture().await;
    let image = Input {
        content: vec![
            Content::Text("picture".into()),
            Content::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
            },
        ],
    };
    submit(&store, branch, ItemId::new(), image).await;
    let covered = claim(&store, branch).await;
    let first = text(&covered, 1, "old answer", Some(provider("covered")));
    confirm(
        &store,
        &covered,
        vec![first.clone()],
        Usage::default(),
        true,
    )
    .await;
    store
        .finish_execution(covered.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    submit(&store, branch, ItemId::new(), "after prefix".into()).await;
    let turn = claim(&store, branch).await;
    let old = text(&turn, 1, "before summary", Some(provider("old")));
    let marker = summary_item(
        &turn,
        2,
        ItemSummary::Finished {
            text: "picture summarized".into(),
            covered: TurnCursor::EndOfTurn {
                turn_id: covered.id,
            },
            elapsed_seconds: 0,
        },
    );
    let new = text(&turn, 3, "after summary", Some(provider("new")));
    confirm(
        &store,
        &turn,
        vec![old.clone(), marker, new.clone()],
        Usage::default(),
        true,
    )
    .await;
    store
        .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    let path = store.context(branch, None).await.unwrap();
    assert_eq!(path[0].1[1].provider, None);
    assert_eq!(path[1].1[1].provider, None);
    assert_eq!(path[1].1[3].provider, new.provider);
    assert_eq!(*store.item(first.id).await.unwrap(), first);
    assert_eq!(*store.item(old.id).await.unwrap(), old);
    assert_eq!(*store.item(new.id).await.unwrap(), new);
    let projected = load_context(&store, branch, None, "p/m", "openai", "m", 8000)
        .await
        .unwrap()
        .model;
    assert_eq!(projected.summary(), Some("picture summarized"));
    assert_eq!(projected.history().len(), 1);
    assert_eq!(projected.history()[0].0.text(), "after prefix");
    let fork = BranchId::new();
    store
        .fork(
            session,
            fork,
            Some(TurnCursor::EndOfTurn { turn_id: turn.id }),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let inherited = store.context(fork, None).await.unwrap();
    assert!(inherited
        .iter()
        .flat_map(|(_, items)| items)
        .all(|item| item.provider.is_none()));
    assert_eq!(*store.item(new.id).await.unwrap(), new);
    store.close().await.unwrap();
}
