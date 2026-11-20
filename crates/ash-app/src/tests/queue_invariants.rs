//! Queue ordering and execution-local promotion invariants over canonical Items.
use super::*;
use crate::storage::{transactions::Confirmation, StartPermission};
use ash_core::{InputMode, Submission, TurnState};
use std::collections::HashSet;

async fn fixture() -> (tempfile::TempDir, Store, SessionId, BranchId) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    (dir, store, session, branch)
}

async fn submit(store: &Store, branch: BranchId, text: &str, mode: InputMode) -> Arc<Item> {
    store
        .send_mode(branch, ItemId::new(), text.into(), None, None, mode)
        .await
        .unwrap()
        .0
}

fn submission(item: &Item) -> &Submission {
    match &item.body {
        ItemBody::Message {
            submission: Some(value),
            ..
        } => value,
        _ => panic!("fixture input must retain submission facts"),
    }
}

async fn claim(store: &Store, branch: BranchId, permission: StartPermission) -> (Arc<Item>, Turn) {
    store
        .claim_authorized(branch, permission)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn withdrawn_queue_head_preserves_startable_fifo_and_inject_remains_passive() {
    let (_dir, store, session, branch) = fixture().await;
    let inject = submit(&store, branch, "passive", InputMode::Inject).await;
    assert!(store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .is_none());
    let first = submit(&store, branch, "withdraw", InputMode::Followup).await;
    let steer = submit(&store, branch, "next steer", InputMode::Steer).await;
    let followup = submit(&store, branch, "next followup", InputMode::Followup).await;
    assert!(submission(&inject).queue_order.0 < submission(&first).queue_order.0);
    assert!(submission(&first).queue_order.0 < submission(&steer).queue_order.0);
    assert!(submission(&steer).queue_order.0 < submission(&followup).queue_order.0);
    assert_eq!(store.withdraw(session, first.id).await.unwrap(), first);
    assert!(
        matches!(store.turn(first.turn_id).await.unwrap().state, TurnState::Withdrawn { first_item, .. } if first_item == first.id)
    );
    let (chosen, turn) = claim(&store, branch, StartPermission::Queued).await;
    assert_eq!(chosen.id, steer.id);
    assert_eq!(submission(&chosen), submission(&steer));
    store
        .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    let (chosen, turn) = claim(&store, branch, StartPermission::Queued).await;
    assert_eq!(chosen.id, followup.id);
    assert_eq!(submission(&chosen), submission(&followup));
    store
        .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    assert!(store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .is_none());
    let (chosen, turn) = claim(&store, branch, StartPermission::Resume).await;
    assert_eq!(chosen.id, inject.id);
    assert_eq!(submission(&chosen), submission(&inject));
    store
        .finish_execution(turn.id, TurnResult::Yielded, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn withdrawing_a_promoted_followup_preserves_original_submission_through_finish() {
    let (_dir, store, session, branch) = fixture().await;
    let _trigger = submit(&store, branch, "trigger", InputMode::Followup).await;
    let (_, running) = claim(&store, branch, StartPermission::Queued).await;
    let promoted = submit(&store, branch, "promoted", InputMode::Followup).await;
    let grants: HashSet<_> = [promoted.id].into();
    assert!(!store
        .input_available(branch, running.id, HashSet::new(), HashSet::new())
        .await
        .unwrap());
    assert!(store
        .input_available(branch, running.id, grants.clone(), HashSet::new())
        .await
        .unwrap());
    assert_eq!(
        store.withdraw(session, promoted.id).await.unwrap(),
        promoted
    );
    assert!(!store
        .input_available(branch, running.id, grants, HashSet::new())
        .await
        .unwrap());
    let withdrawn = store.turn(promoted.turn_id).await.unwrap();
    assert!(
        matches!(withdrawn.state, TurnState::Withdrawn { first_item, .. } if first_item == promoted.id)
    );
    assert_eq!(
        submission(&store.item(promoted.id).await.unwrap()).original_mode,
        InputMode::Followup
    );
    store
        .finish_execution(running.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    assert_eq!(store.item(promoted.id).await.unwrap(), promoted);
    assert_eq!(store.turn(promoted.turn_id).await.unwrap(), withdrawn);
    assert!(store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn consuming_another_branches_input_rolls_back_the_entire_batch() {
    let (_dir, store, session, original) = fixture().await;
    let sibling = BranchId::new();
    store
        .fork(
            session,
            sibling,
            None,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let foreign = submit(&store, sibling, "sibling", InputMode::Steer).await;
    store
        .select_branch(
            session,
            original,
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let trigger = submit(&store, original, "trigger", InputMode::Followup).await;
    let (_, running) = claim(&store, original, StartPermission::Queued).await;
    let local = submit(&store, original, "local", InputMode::Steer).await;
    let before = store.turn(running.id).await.unwrap();
    let items = store.items(running.id).await.unwrap();
    let batch = Confirmation {
        expected_next_position: 1,
        items: vec![],
        consume: vec![local.id, foreign.id],
        accept_initial: true,
        usage: Usage {
            input_tokens: 12,
            output_tokens: 4,
            generation_ms: 2,
        },
    };
    assert!(matches!(
        store.confirm(running.id, batch, HashSet::new()).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(store.turn(running.id).await.unwrap(), before);
    assert_eq!(store.items(running.id).await.unwrap(), items);
    assert_eq!(store.item(trigger.id).await.unwrap().turn_id, running.id);
    assert_eq!(store.item(local.id).await.unwrap(), local);
    assert_eq!(store.item(foreign.id).await.unwrap(), foreign);
    assert!(
        matches!(store.turn(local.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == local.id)
    );
    assert!(
        matches!(store.turn(foreign.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == foreign.id)
    );
    assert_eq!(
        store
            .inbox(original)
            .await
            .unwrap()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        [local.id]
    );
    assert_eq!(
        store
            .inbox(sibling)
            .await
            .unwrap()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        [foreign.id]
    );
    store
        .finish_execution(running.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn recovery_discards_unconsumed_promotion_without_reordering_or_granting_start() {
    let (dir, store, session, branch) = fixture().await;
    let trigger = submit(&store, branch, "trigger", InputMode::Followup).await;
    let (_, running) = claim(&store, branch, StartPermission::Queued).await;
    let promoted = submit(&store, branch, "promoted", InputMode::Followup).await;
    let later = submit(&store, branch, "later", InputMode::Followup).await;
    let grants: HashSet<_> = [promoted.id].into();
    assert!(!store
        .input_available(branch, running.id, HashSet::new(), HashSet::new())
        .await
        .unwrap());
    assert!(store
        .input_available(branch, running.id, grants, HashSet::new())
        .await
        .unwrap());
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert!(matches!(
        store.turn(running.id).await.unwrap().state,
        TurnState::Finished {
            result: TurnResult::Interrupted,
            consumed_through: None,
            ..
        }
    ));
    assert_eq!(store.item(trigger.id).await.unwrap().turn_id, running.id);
    assert_eq!(store.item(promoted.id).await.unwrap(), promoted);
    assert_eq!(store.item(later.id).await.unwrap(), later);
    assert_eq!(
        submission(&store.item(promoted.id).await.unwrap()).original_mode,
        InputMode::Followup
    );
    assert_eq!(
        store
            .inbox(branch)
            .await
            .unwrap()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        [promoted.id, later.id]
    );
    assert!(
        matches!(store.turn(promoted.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == promoted.id)
    );
    assert!(
        matches!(store.turn(later.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == later.id)
    );
    assert_eq!(
        store.session(session).await.unwrap().selected_branch_id,
        branch
    );
    let (chosen, next) = claim(&store, branch, StartPermission::Queued).await;
    assert_eq!(chosen.id, promoted.id);
    assert_eq!(submission(&chosen), submission(&promoted));
    assert!(!store
        .input_available(branch, next.id, HashSet::new(), HashSet::new())
        .await
        .unwrap());
    store
        .finish_execution(next.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();
}
