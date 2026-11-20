//! Session activity is a monotonic ingress fact, not execution or read time.
use super::*;
use crate::storage::transactions::{self as tx, Admission, Confirmation, SubmissionRequest};
use ash_core::{InputMode, ItemRef, MessageContent, MessageSource, Reference, TurnState};

const INPUT: &str = "2999-01-19T00:00:00.000000000Z";
const START: &str = "2999-01-20T00:00:00.000000000Z";
const QUEUED: &str = "2999-01-21T00:00:00.000000000Z";
const EARLIER: &str = "2000-01-01T00:00:00.000000000Z";

async fn fixture() -> (tempfile::TempDir, Store, Session) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).await.unwrap();
    let id = store_root(&store, directory.path()).await;
    let owner = store.session(id).await.unwrap();
    (directory, store, owner)
}

fn submission(
    owner: &Session,
    mode: InputMode,
    source: MessageSource,
    at: &str,
) -> SubmissionRequest {
    SubmissionRequest {
        branch_id: owner.selected_branch_id,
        item_id: ItemId::new(),
        turn_id: ash_core::TurnId::new(),
        input: "explicit timestamp fixture".into(),
        source,
        mode,
        reply_to: None,
        created_at: at.into(),
    }
}

async fn submit(store: &Store, request: SubmissionRequest) -> Item {
    store.call(move |c| tx::submit(c, &request)).await.unwrap()
}

async fn admit(store: &Store, owner: &Session) -> Turn {
    let branch = owner.selected_branch_id;
    store
        .call(move |c| tx::admit(c, branch, Admission::Queued, START))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn submission_modes_replay_and_clock_rollback_preserve_monotonic_activity_atomically() {
    for mode in [InputMode::Followup, InputMode::Steer, InputMode::Inject] {
        for agent_source in [false, true] {
            let (_directory, store, owner) = fixture().await;
            let source = if agent_source {
                MessageSource::Agent {
                    source: Reference::Item {
                        target: ItemRef {
                            session_id: owner.id,
                            item_id: ItemId::new(),
                            content_index: None,
                        },
                    },
                }
            } else {
                MessageSource::User
            };
            let request = submission(&owner, mode, source, INPUT);
            let input = submit(&store, request.clone()).await;
            let accepted = store.session(owner.id).await.unwrap();
            assert_eq!(accepted.revision, owner.revision + 1);
            let expected = if mode == InputMode::Inject {
                owner.updated_at.as_str()
            } else {
                INPUT
            };
            assert_eq!(accepted.updated_at, expected);
            let mut replay = request.clone();
            replay.created_at = QUEUED.into();
            assert_eq!(submit(&store, replay).await, input);
            assert_eq!(store.session(owner.id).await.unwrap(), accepted);
            let mut rolled_back_clock = request;
            rolled_back_clock.item_id = ItemId::new();
            rolled_back_clock.turn_id = ash_core::TurnId::new();
            rolled_back_clock.created_at = EARLIER.into();
            submit(&store, rolled_back_clock).await;
            let after = store.session(owner.id).await.unwrap();
            assert_eq!(after.updated_at, expected);
            assert_eq!(after.revision, accepted.revision + 1);
            assert_eq!(
                store.inbox(owner.selected_branch_id).await.unwrap().len(),
                2
            );
            store.close().await.unwrap();
        }
    }
    let (_directory, store, owner) = fixture().await;
    let branch_before = store.branch(owner.selected_branch_id).await.unwrap();
    let rejected = submission(&owner, InputMode::Followup, MessageSource::User, INPUT);
    let rejected_id = rejected.item_id;
    let rejected_turn = rejected.turn_id;
    store.call(|c| c.execute_batch("CREATE TRIGGER reject_activity BEFORE UPDATE OF updated_at ON sessions BEGIN SELECT RAISE(ABORT,'reject activity'); END;").map_err(|error| AshError::Storage(error.into()))).await.unwrap();
    assert!(
        matches!(store.call(move |c|tx::submit(c,&rejected)).await,Err(AshError::Storage(error)) if error.to_string().contains("reject activity"))
    );
    assert_eq!(store.session(owner.id).await.unwrap(), owner);
    assert_eq!(
        store.branch(owner.selected_branch_id).await.unwrap(),
        branch_before
    );
    assert!(!store.item_exists(rejected_id).await.unwrap());
    assert!(matches!(
        store.turn(rejected_turn).await,
        Err(AshError::App(AppError::NotFound))
    ));
    store.close().await.unwrap();
}

#[tokio::test]
async fn finish_clamps_clock_rollback_without_replacing_later_queued_activity_and_rolls_back_revision_failure(
) {
    let (_directory, store, owner) = fixture().await;
    let initial = submit(
        &store,
        submission(&owner, InputMode::Followup, MessageSource::User, INPUT),
    )
    .await;
    let turn = admit(&store, &owner).await;
    let answer = Item {
        id: ItemId::new(),
        session_id: owner.id,
        turn_id: turn.id,
        position: 1,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "confirmed".into(),
            }],
            submission: None,
            reply_to: None,
        },
        provider: None,
    };
    let usage = Usage {
        input_tokens: 7,
        output_tokens: 3,
        generation_ms: 11,
    };
    store
        .confirm(
            turn.id,
            Confirmation {
                expected_next_position: 1,
                items: vec![answer.clone()],
                consume: vec![],
                accept_initial: true,
                usage,
            },
            Default::default(),
        )
        .await
        .unwrap();
    let later = submit(
        &store,
        submission(&owner, InputMode::Followup, MessageSource::User, QUEUED),
    )
    .await;
    let before = store.session(owner.id).await.unwrap();
    assert_eq!(before.updated_at, QUEUED);
    let running = store.turn(turn.id).await.unwrap();
    let branch = store.branch(owner.selected_branch_id).await.unwrap();
    store.call(|c| c.execute_batch("CREATE TRIGGER reject_revision BEFORE UPDATE OF revision ON sessions BEGIN SELECT RAISE(ABORT,'reject revision'); END;").map_err(|error| AshError::Storage(error.into()))).await.unwrap();
    assert!(
        matches!(store.call(move |c|tx::finish(c,turn.id,TurnResult::Yielded,usage,EARLIER)).await,Err(AshError::Storage(error)) if error.to_string().contains("reject revision"))
    );
    assert_eq!(store.turn(turn.id).await.unwrap(), running);
    assert_eq!(store.session(owner.id).await.unwrap(), before);
    assert_eq!(
        store.branch(owner.selected_branch_id).await.unwrap(),
        branch
    );
    store.call(|c|c.execute_batch("DROP TRIGGER reject_revision; CREATE TRIGGER reject_activity BEFORE UPDATE OF updated_at ON sessions BEGIN SELECT RAISE(ABORT,'finish must not rewrite activity'); END;").map_err(|error|AshError::Storage(error.into()))).await.unwrap();
    let finished = store
        .call(move |c| tx::finish(c, turn.id, TurnResult::Yielded, usage, EARLIER))
        .await
        .unwrap();
    assert!(
        matches!(&finished.state,TurnState::Finished {started_at,finished_at,usage: actual,consumed_through: Some(consumed),..} if started_at==START && finished_at==START && *actual==usage && *consumed==initial.id)
    );
    let after = store.session(owner.id).await.unwrap();
    assert_eq!(after.updated_at, QUEUED);
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(*store.item(answer.id).await.unwrap(), answer);
    assert_eq!(
        store
            .inbox(owner.selected_branch_id)
            .await
            .unwrap()
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        vec![later.id]
    );
    assert_eq!(
        store
            .call(move |c| tx::finish(c, turn.id, TurnResult::Yielded, usage, EARLIER))
            .await
            .unwrap(),
        finished
    );
    assert_eq!(store.session(owner.id).await.unwrap(), after);
    store.close().await.unwrap();
}

#[tokio::test]
async fn reopening_clamps_interrupted_turns_once_without_changing_activity_or_idle_sessions() {
    let (directory, store, first) = fixture().await;
    let second = store_root(&store, directory.path()).await;
    let second = store.session(second).await.unwrap();
    let idle = store_root(&store, directory.path()).await;
    let idle_before = store.session(idle).await.unwrap();
    let mut executions = Vec::new();
    for owner in [&first, &second] {
        submit(
            &store,
            submission(owner, InputMode::Followup, MessageSource::User, INPUT),
        )
        .await;
        let turn = admit(&store, owner).await;
        submit(
            &store,
            submission(owner, InputMode::Followup, MessageSource::User, QUEUED),
        )
        .await;
        executions.push((turn, store.session(owner.id).await.unwrap()));
    }
    // The real reopen clock is earlier than the explicit 2999 execution start.
    assert!(crate::storage::now().as_str() < START);
    store.close().await.unwrap();
    let reopened = Store::open(directory.path()).await.unwrap();
    for (turn, before) in &executions {
        let recovered = reopened.turn(turn.id).await.unwrap();
        assert!(
            matches!(&recovered.state,TurnState::Finished {started_at,finished_at,result:TurnResult::Interrupted,..} if started_at==START && finished_at==START)
        );
        let after = reopened.session(turn.session_id).await.unwrap();
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(after.updated_at, QUEUED);
        assert_eq!(after.revision, before.revision + 1);
        assert_eq!(reopened.inbox(turn.branch_id).await.unwrap().len(), 1);
        assert_eq!(
            reopened.last_result(turn.session_id).await.unwrap(),
            Some(TurnResult::Interrupted)
        );
    }
    assert_eq!(reopened.session(idle).await.unwrap(), idle_before);
    let mut edited = reopened.session(first.id).await.unwrap();
    edited.title = Some("metadata edit".into());
    reopened
        .update_session(edited.clone(), edited.revision)
        .await
        .unwrap();
    assert_eq!(reopened.session(first.id).await.unwrap().updated_at, QUEUED);
    reopened.projects().await.unwrap();
    reopened.sessions(None, Some(first.id)).await.unwrap();
    reopened.history(first.selected_branch_id).await.unwrap();
    let first_after = reopened.session(first.id).await.unwrap();
    let second_after = reopened.session(second.id).await.unwrap();
    assert_eq!(first_after.updated_at, QUEUED);
    reopened.close().await.unwrap();
    let again = Store::open(directory.path()).await.unwrap();
    assert_eq!(again.session(first.id).await.unwrap(), first_after);
    assert_eq!(again.session(second.id).await.unwrap(), second_after);
    assert_eq!(again.session(idle).await.unwrap(), idle_before);
    again.close().await.unwrap();
}
