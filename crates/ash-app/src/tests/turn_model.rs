//! Turn and Item identity, history, and lifecycle through the real Store.
use super::*;
use crate::goals::{GoalAction, GoalState};
use ash_core::InputMode;

#[tokio::test]
async fn original_followup_identity_survives_promotion_consumption_and_withdrawn_replay() {
    use crate::storage::{transactions::Confirmation, StartPermission};
    use ash_core::{MessageContent, TurnState};
    for consume in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let session = store_root(&store, dir.path()).await;
        let branch = store.session(session).await.unwrap().selected_branch_id;
        store
            .send_mode(
                branch,
                ItemId::new(),
                "trigger".into(),
                None,
                None,
                InputMode::Followup,
            )
            .await
            .unwrap();
        let (_, execution) = store
            .claim_authorized(branch, StartPermission::Queued)
            .await
            .unwrap()
            .unwrap();
        let id = ItemId::new();
        let input = Input::user("original followup body");
        let (submitted, inserted) = store
            .send_mode(branch, id, input.clone(), None, None, InputMode::Followup)
            .await
            .unwrap();
        assert!(inserted);
        assert!(
            matches!(&submitted.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == InputMode::Followup)
        );
        assert!(
            matches!(store.turn(submitted.turn_id).await.unwrap().state, TurnState::Pending { first_item } if first_item == id)
        );
        let usage = Usage {
            input_tokens: 17,
            output_tokens: 3,
            generation_ms: 2,
        };
        let settled = if consume {
            let (turn, items) = store
                .confirm(
                    execution.id,
                    Confirmation {
                        expected_next_position: 1,
                        items: vec![],
                        consume: vec![id],
                        accept_initial: true,
                        usage,
                    },
                    [id].into(),
                )
                .await
                .unwrap();
            assert!(
                matches!(turn.state, TurnState::Running { consumed_through: Some(last), usage: actual, .. } if last == id && actual == usage)
            );
            assert_eq!(items.iter().filter(|item| item.id == id).count(), 1);
            let stored = store.item(id).await.unwrap();
            assert_eq!(stored.turn_id, execution.id);
            stored
        } else {
            let withdrawn = store.withdraw(session, id).await.unwrap();
            assert!(
                matches!(store.turn(withdrawn.turn_id).await.unwrap().state, TurnState::Withdrawn { first_item, .. } if first_item == id)
            );
            withdrawn
        };
        let (retried, inserted) = store
            .send_mode(branch, id, input, None, None, InputMode::Followup)
            .await
            .unwrap();
        assert!(
            !inserted,
            "retry must not recreate the original queued input"
        );
        assert_eq!(retried, settled);
        assert_eq!(retried.id, id);
        assert!(
            matches!(&retried.body, ItemBody::Message { content, submission: Some(submission), .. }
            if content == &vec![MessageContent::Text { text: "original followup body".into() }] && submission.original_mode == InputMode::Followup)
        );
        assert_eq!(store.queued_count(session).await.unwrap(), 0);
        let copies: i64 = store
            .call(move |c| {
                c.query_row(
                    "SELECT count(*) FROM items WHERE id=?1",
                    [id.to_string()],
                    |row| row.get(0),
                )
                .map_err(|error| AshError::Storage(error.into()))
            })
            .await
            .unwrap();
        assert_eq!(copies, 1);
        assert_eq!(
            store
                .items(execution.id)
                .await
                .unwrap()
                .iter()
                .filter(|item| item.id == id)
                .count(),
            usize::from(consume)
        );
        store
            .finish_execution(
                execution.id,
                TurnResult::Cancelled,
                if consume { usage } else { Usage::default() },
            )
            .await
            .unwrap();
        store.close().await.unwrap();
    }
}

#[tokio::test]
async fn preserved_receipt_prefix_locates_its_real_execution_without_inventing_a_run() {
    use crate::storage::{transactions::Confirmation, StartPermission};
    use ash_core::{ItemRef, Reference, TurnCursor, TurnRef, TurnState};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let trigger = ItemId::new();
    store
        .send_mode(
            branch,
            trigger,
            "trigger".into(),
            None,
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let mut inputs = vec![];
    for text in ["earlier human supplement", "edited human supplement"] {
        let id = ItemId::new();
        store
            .send_mode(branch, id, text.into(), None, None, InputMode::Followup)
            .await
            .unwrap();
        inputs.push(id);
    }
    let usage = Usage {
        input_tokens: 31,
        output_tokens: 7,
        generation_ms: 4,
    };
    confirm_parts(
        &store,
        &execution,
        &[
            Part::text("confirmed before the input batch"),
            Part::new(PartBody::Reasoning {
                text: "recorded reasoning".into(),
                elapsed_seconds: 1,
            }),
        ],
        usage,
        true,
    )
    .await;
    let after = Item {
        id: ItemId::new(),
        session_id: session,
        turn_id: execution.id,
        position: 5,
        body: crate::turn_parts::body(&Part::text("after batch"), |_, _| unreachable!())
            .unwrap()
            .unwrap(),
        provider: None,
    };
    store
        .confirm(
            execution.id,
            Confirmation {
                expected_next_position: 3,
                items: vec![after],
                consume: inputs.clone(),
                accept_initial: false,
                usage,
            },
            inputs.iter().copied().collect(),
        )
        .await
        .unwrap();
    let (original, _) = store
        .finish_execution(
            execution.id,
            TurnResult::Stopped(StopReason::EndTurn),
            usage,
        )
        .await
        .unwrap();
    let canonical = store.items(execution.id).await.unwrap();
    let revision = store.session(session).await.unwrap().revision;
    let (edited, draft) = store
        .edit(inputs[1], BranchId::new(), revision)
        .await
        .unwrap();
    assert_eq!(draft.text(), "edited human supplement");
    let cursor = TurnCursor::ThroughItem {
        turn_id: execution.id,
        item_id: inputs[0],
    };
    assert_eq!(edited.fork, Some(cursor));
    let history = store.context(edited.id, None).await.unwrap();
    assert_eq!(history.len(), 1);
    let (source, prefix) = &history[0];
    assert_eq!(source, &original);
    assert!(
        matches!(&source.state, TurnState::Finished { usage: actual, result: TurnResult::Stopped(StopReason::EndTurn), .. } if *actual == usage)
    );
    assert_eq!(prefix.len(), 4);
    assert_eq!(prefix, &canonical[..4]);
    assert_eq!(prefix.last().unwrap().id, inputs[0]);
    assert!(!prefix.iter().any(|item| item.id == inputs[1]));
    assert_eq!(store.item(inputs[0]).await.unwrap().turn_id, execution.id);
    let exact_evidence = vec![
        Reference::Slice {
            session_id: session,
            cursor,
        },
        Reference::Item {
            target: ItemRef {
                session_id: session,
                item_id: inputs[0],
                content_index: None,
            },
        },
    ];
    let goal = store
        .update_goal(
            session,
            0,
            GoalAction::Create {
                content: "retain evidence of exactly the preserved prefix".into(),
            },
            None,
        )
        .await
        .unwrap();
    let completed = store
        .update_goal(
            session,
            goal.revision,
            GoalAction::Complete {
                claim: "this prefix, not the original whole execution".into(),
                evidence: exact_evidence.clone(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(completed.revision, goal.revision + 1);
    assert!(
        matches!(&completed.goal.as_ref().unwrap().state, GoalState::Completed { evidence, .. } if evidence == &exact_evidence)
    );
    assert_ne!(
        exact_evidence[0],
        Reference::Turn {
            target: TurnRef {
                session_id: session,
                turn_id: execution.id
            }
        }
    );
    assert_eq!(store.goal(session).await.unwrap(), completed);
    assert_eq!(store.turn(execution.id).await.unwrap(), original);
    assert_eq!(store.items(execution.id).await.unwrap(), canonical);
    assert_eq!(store.queued_count(session).await.unwrap(), 0);
    store.close().await.unwrap();
    let reopened = Store::open(dir.path()).await.unwrap();
    assert_eq!(reopened.context(edited.id, None).await.unwrap(), history);
    assert_eq!(reopened.goal(session).await.unwrap(), completed);
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn an_empty_failed_compaction_is_a_durable_finished_execution_at_the_branch_head() {
    use ash_core::{TurnCursor, TurnHead, TurnKind, TurnState};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    let execution = store.compact(branch).await.unwrap();
    assert!(matches!(
        execution.state,
        TurnState::Running {
            execution: TurnKind::Compaction,
            ..
        }
    ));
    assert!(store.items(execution.id).await.unwrap().is_empty());
    assert_eq!(
        store.branch(branch).await.unwrap().head,
        Some(TurnHead::Running {
            turn_id: execution.id
        })
    );
    let result = TurnResult::Failed("preparation failed before any Summary".into());
    let (finished, _) = store
        .finish_execution(execution.id, result.clone(), Usage::default())
        .await
        .unwrap();
    assert!(
        matches!(&finished.state, TurnState::Finished { execution: TurnKind::Compaction, result: actual, .. } if actual == &result)
    );
    assert!(store.items(execution.id).await.unwrap().is_empty());
    let head = Some(TurnHead::Fixed {
        cursor: TurnCursor::EndOfTurn {
            turn_id: execution.id,
        },
    });
    assert_eq!(store.branch(branch).await.unwrap().head, head);
    store.close().await.unwrap();
    let reopened = Store::open(dir.path()).await.unwrap();
    assert_eq!(reopened.turn(execution.id).await.unwrap(), finished);
    assert_eq!(reopened.branch(branch).await.unwrap().head, head);
    assert_eq!(
        reopened.context(branch, None).await.unwrap(),
        vec![(finished, vec![])]
    );
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn goal_provenance_can_retain_an_unconfirmed_item_but_completion_evidence_cannot() {
    use ash_core::{InvocationRef, Reference};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let session = store_root(&store, dir.path()).await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    store
        .send_mode(
            branch,
            ItemId::new(),
            "active tool caller".into(),
            None,
            None,
            InputMode::Followup,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim_authorized(branch, crate::storage::StartPermission::Queued)
        .await
        .unwrap()
        .unwrap();
    let tool_item_id = ItemId::new();
    let source = Reference::Invocation {
        target: InvocationRef {
            session_id: session,
            turn_id: execution.id,
            tool_item_id,
        },
    };
    let record = store
        .update_goal(
            session,
            0,
            GoalAction::Create {
                content: "preserve operation provenance".into(),
            },
            Some(source.clone()),
        )
        .await
        .unwrap();
    assert_eq!(record.updated_by.as_ref(), Some(&source));
    assert!(!store.item_exists(tool_item_id).await.unwrap());
    let error = store
        .update_goal(
            session,
            record.revision,
            GoalAction::Complete {
                claim: "not confirmed evidence".into(),
                evidence: vec![source.clone()],
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, AshError::App(AppError::Forbidden)));
    assert_eq!(
        store.goal(session).await.unwrap(),
        record,
        "failed evidence validation must not advance the Goal revision"
    );
    store
        .finish_execution(execution.id, TurnResult::Cancelled, Usage::default())
        .await
        .unwrap();
    assert!(!store.item_exists(tool_item_id).await.unwrap());
    assert_eq!(store.goal(session).await.unwrap(), record);
    store.close().await.unwrap();
    let reopened = Store::open(dir.path()).await.unwrap();
    assert_eq!(reopened.goal(session).await.unwrap(), record);
    assert!(!reopened.item_exists(tool_item_id).await.unwrap());
    reopened.close().await.unwrap();
}
