use super::*;
use ash_core::{
    BudgetCheckpoint, ModelContext, ModelId, RequestEstimate, RequestScope,
    REQUEST_ESTIMATE_VERSION,
};

fn request(context: ModelContext) -> ModelRequest {
    ModelRequest {
        model: ModelId::new("m"),
        session_id: None,
        system: None,
        context,
        tools: vec![],
        max_tokens: None,
    }
}

fn estimate() -> RequestEstimate {
    RequestEstimate {
        input_tokens: 120,
        output_reserve: None,
        payload_bytes: None,
        version: REQUEST_ESTIMATE_VERSION,
    }
}

async fn load(store: &Store, branch: BranchId) -> ModelContext {
    load_context(store, branch, None, "p/m", "openai", "m", 32)
        .await
        .unwrap()
        .model
}

async fn checkpoint_response(
    store: &Store,
    branch: BranchId,
) -> (ItemId, ash_core::TurnId, BudgetCheckpoint) {
    let input = ItemId::new();
    store
        .send_mode(
            branch,
            input,
            "measured question".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let measured = request(load(store, branch).await);
    let checkpoint = BudgetCheckpoint {
        version: REQUEST_ESTIMATE_VERSION,
        scope: RequestScope::capture(measured.view(), "p/m", None),
        estimated_input: 100,
        observed_input: 150,
    };
    let parts = [
        Part::text("answer"),
        Part::new(PartBody::ResponseEnd {
            budget: Some(checkpoint.clone()),
        }),
    ];
    let items = parts
        .iter()
        .enumerate()
        .map(|(index, part)| Item {
            id: ItemId::new(),
            session_id: execution.session_id,
            turn_id: execution.id,
            position: index as u64 + 1,
            body: crate::turn_parts::body(part, |_, _| {
                unreachable!("no summary in checkpoint fixture")
            })
            .unwrap()
            .unwrap(),
            provider: None,
        })
        .collect();
    store
        .confirm(
            execution.id,
            crate::storage::transactions::Confirmation {
                expected_next_position: 1,
                items,
                consume: vec![],
                accept_initial: true,
                usage: Usage::default(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    store
        .finish_execution(execution.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    (input, execution.id, checkpoint)
}

#[tokio::test]
async fn checkpoint_restores_after_reopen_and_follows_only_the_selected_fork_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let (input, execution, checkpoint) = checkpoint_response(&store, branch).await;
    store.close().await.unwrap();

    let store = Store::open(dir.path()).await.unwrap();
    let restored = load(&store, branch).await;
    assert_eq!(restored.budget_checkpoint(), Some(&checkpoint));
    assert_eq!(
        checkpoint.calibrated_tokens(request(restored).view(), "p/m", None, estimate()),
        Some(170)
    );
    let inherited = BranchId::new();
    store
        .fork(
            session,
            inherited,
            Some(ash_core::TurnCursor::EndOfTurn { turn_id: execution }),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    assert_eq!(
        load(&store, inherited).await.budget_checkpoint(),
        Some(&checkpoint)
    );
    let before = BranchId::new();
    store
        .fork(
            session,
            before,
            Some(ash_core::TurnCursor::ThroughItem {
                turn_id: execution,
                item_id: input,
            }),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    assert!(load(&store, before).await.budget_checkpoint().is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn copied_checkpoint_retains_calibration_without_message_or_session_identity() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let (_, _, checkpoint) = checkpoint_response(&store, branch).await;
    let destination = SessionId::new();
    store.copy_session(session, destination).await.unwrap();
    let copied = store.session(destination).await.unwrap().selected_branch_id;
    let context = load(&store, copied).await;
    assert_eq!(context.budget_checkpoint(), Some(&checkpoint));
    assert_eq!(
        checkpoint.calibrated_tokens(request(context).view(), "p/m", None, estimate()),
        Some(170)
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn history_compaction_keeps_a_token_sized_tail_and_maps_its_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    stored_response(&store, session, &"old ".repeat(250)).await;
    let mut responses = Vec::new();
    for index in 0..6 {
        responses.push(
            stored_response(&store, session, &format!("recent {index}"))
                .await
                .1,
        );
    }
    store
        .send_mode(
            branch,
            ItemId::new(),
            "current".into(),
            None,
            None,
            ash_core::InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let loaded = load_context(
        &store,
        branch,
        Some(execution.id),
        "p/m",
        "openai",
        "m",
        500,
    )
    .await
    .unwrap();
    let plan = loaded.compaction.unwrap();
    assert_eq!(plan.prefix.history().len(), 3);
    assert!(
        matches!(plan.covered, ash_core::TurnCursor::ThroughItem { turn_id, .. } if turn_id == responses[1].id)
    );
    assert_eq!(
        loaded.model.history().len() - plan.prefix.history().len(),
        4
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn editing_the_measured_input_does_not_restore_its_later_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let (input, _, checkpoint) = checkpoint_response(&store, branch).await;
    let edited = BranchId::new();
    store
        .edit(
            input,
            edited,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let context = load(&store, edited).await;
    assert!(context.budget_checkpoint().is_none());
    assert_eq!(
        checkpoint.calibrated_tokens(request(context).view(), "p/m", None, estimate()),
        None
    );
    store.close().await.unwrap();
}
