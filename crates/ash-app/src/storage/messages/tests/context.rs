use super::*;
use ash_core::{ContextRecord, ContextUpdate};

fn frozen_record() -> ContextRecord {
    ContextRecord {
        update: ContextUpdate::Instructions { files: vec![] },
        text: "frozen section from an older renderer".into(),
        model_text: "frozen update from an older renderer".into(),
    }
}

fn context_parts() -> Vec<Part> {
    vec![
        Part::new(PartBody::ContextBaseline {
            values: vec![frozen_record()],
            system: "frozen system prefix".into(),
        }),
        Part::new(PartBody::Context {
            update: frozen_record(),
        }),
        Part::text("public answer"),
        Part::new(PartBody::ResponseEnd {
            budget: Some(ash_core::BudgetCheckpoint {
                version: ash_core::REQUEST_ESTIMATE_VERSION,
                scope: ash_core::RequestScope {
                    identity: "private request identity".into(),
                    prefix_len: 1,
                    prefix_hash: "private measured prefix".into(),
                },
                estimated_input: 100,
                observed_input: 150,
            }),
        }),
        Part::new(PartBody::ContinuationReset),
    ]
}

#[test]
fn public_reads_project_context_updates_and_hide_internal_markers() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, execution) = claim(&mut c, root.id);
    let parts = context_parts();
    confirm(&mut c, execution.id, parts.clone(), Usage::default(), &[]).unwrap();

    let overview = public_message(&c, root.session_id, execution.id).unwrap();
    assert_eq!(overview.overview.process_count, 1);
    assert_eq!(overview.parts.len(), 1);
    assert_eq!(overview.parts[0].id, parts[2].id);
    assert_eq!(
        overview.overview.copy.as_ref().unwrap().confirmed_through,
        Some(parts[2].id)
    );
    let page = process_page(
        &c,
        root.session_id,
        execution.id,
        crate::ProcessPosition::Latest,
        &[],
    )
    .unwrap();
    assert_eq!(
        page.parts.iter().map(|part| part.id).collect::<Vec<_>>(),
        vec![parts[1].id, parts[2].id]
    );
    assert_eq!(
        page.parts[0].body,
        crate::PartContent::Context {
            update: frozen_record().update,
        }
    );
    let public = serde_json::to_string(&(overview, page)).unwrap();
    for hidden in [
        "frozen section",
        "frozen update",
        "frozen system",
        "context_baseline",
        "response_end",
        "continuation_reset",
        "private request identity",
        "private measured prefix",
        "observed_input",
    ] {
        assert!(!public.contains(hidden), "leaked {hidden}: {public}");
    }
    for marker in [&parts[0], &parts[3], &parts[4]] {
        let result = process_page(
            &c,
            root.session_id,
            execution.id,
            crate::ProcessPosition::Anchor {
                cursor: crate::ProcessCursor {
                    session_id: root.session_id,
                    message_id: execution.id,
                    part_id: marker.id,
                    confirmed_through: Some(parts[2].id),
                },
            },
            &[],
        );
        assert!(matches!(result, Err(AshError::App(AppError::Conflict))));
    }
}

#[test]
fn legacy_response_end_payload_without_budget_still_round_trips() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, execution) = claim(&mut c, root.id);
    let marker = Part::new(PartBody::ResponseEnd { budget: None });
    confirm(
        &mut c,
        execution.id,
        vec![marker.clone()],
        Usage::default(),
        &[],
    )
    .unwrap();
    let payload: String = c
        .query_row(
            "SELECT payload FROM message_parts WHERE id=?1",
            [marker.id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(payload, r#"{"kind":"response_end"}"#);
    assert_eq!(message(&c, execution.id).unwrap().parts, vec![marker]);
}

#[test]
fn context_without_frozen_text_is_not_rebuilt_from_the_current_renderer() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, execution) = claim(&mut c, root.id);
    let context = Part::new(PartBody::Context {
        update: frozen_record(),
    });
    confirm(
        &mut c,
        execution.id,
        vec![context.clone()],
        Usage::default(),
        &[],
    )
    .unwrap();
    c.execute_batch("DROP TRIGGER message_part_update").unwrap();
    c.execute(
        "UPDATE message_parts SET payload=?1 WHERE id=?2",
        params![
            encode(&crate::PartContent::Context {
                update: frozen_record().update
            })
            .unwrap(),
            context.id.to_string()
        ],
    )
    .unwrap();
    assert!(message(&c, execution.id).is_err());
}

#[test]
fn editing_received_input_preserves_frozen_context_and_internal_markers_in_the_prefix() {
    let (mut c, root) = fixture();
    submit(&mut c, root.id, "question");
    let (_, execution) = claim(&mut c, root.id);
    let input = submit(&mut c, root.id, "edit this input");
    promote_input(&mut c, root.id, input.id, execution.id).unwrap();
    let prefix = context_parts();
    let receipt = Part::new(PartBody::Received {
        input_ids: vec![input.id],
    });
    let mut parts = prefix.clone();
    parts.extend([receipt.clone(), Part::text("discarded suffix")]);
    confirm(
        &mut c,
        execution.id,
        parts,
        Usage::default(),
        &[Consumption {
            input: input.id,
            part: receipt.id,
        }],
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
    let rev = revision(&c, root.session_id);
    let (edited, _) = edit(&mut c, input.id, BranchId::new(), rev).unwrap();
    let preserved = message(&c, edited.head_message_id.unwrap()).unwrap();
    assert_eq!(
        preserved
            .parts
            .iter()
            .map(|part| &part.body)
            .collect::<Vec<_>>(),
        prefix.iter().map(|part| &part.body).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn frozen_context_and_markers_survive_store_reopen_fork_and_copy() {
    let dir = tempfile::tempdir().unwrap();
    let store = super::super::super::Store::open(dir.path()).await.unwrap();
    let project = store
        .register_project(dir.path().into(), None)
        .await
        .unwrap();
    let session = SessionId::new();
    let branch = BranchId::new();
    store
        .create_session(crate::Session {
            id: session,
            project_id: project.id,
            parent_id: None,
            root_id: session,
            selected_branch_id: branch,
            name: "frozen context".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            created_at: TIME.into(),
            updated_at: TIME.into(),
        })
        .await
        .unwrap();
    store
        .send(
            branch,
            MessageId::new(),
            Input::user("question"),
            None,
            None,
        )
        .await
        .unwrap();
    let (_, execution) = store.claim(branch).await.unwrap().unwrap();
    let expected = context_parts();
    store
        .confirm(execution.id, expected.clone(), Usage::default(), vec![])
        .await
        .unwrap();
    store
        .finish(execution.id, MessageResult::Yielded, Usage::default())
        .await
        .unwrap();
    store.close().await.unwrap();

    let store = super::super::super::Store::open(dir.path()).await.unwrap();
    let restored = store.message(execution.id).await.unwrap();
    assert_eq!(restored.parts, expected);
    let fork_id = BranchId::new();
    let rev = store.session(session).await.unwrap().revision;
    store
        .fork(session, fork_id, Some(execution.id), rev)
        .await
        .unwrap();
    assert_eq!(
        store.context(fork_id).await.unwrap().last().unwrap().parts,
        expected
    );
    let destination = SessionId::new();
    store.copy_session(session, destination).await.unwrap();
    let copied = store.session(destination).await.unwrap();
    let context = store.context(copied.selected_branch_id).await.unwrap();
    assert_eq!(
        context
            .last()
            .unwrap()
            .parts
            .iter()
            .map(|part| &part.body)
            .collect::<Vec<_>>(),
        expected.iter().map(|part| &part.body).collect::<Vec<_>>()
    );
    store.close().await.unwrap();
}
