//! Deterministic plumbing coverage, not a test of an LLM understanding references.
//! Summaries are synthetic; covered images leave model context, not durable history.
use super::*;
use ash_core::{
    Content, ItemSummary, MessageContent, ModelId, ToolCallId, ToolProgress, TurnCursor, TurnHead,
    TurnState,
};
use std::path::Path;

const NOTE: &str = "verification code: apricot-731\n";
const IMAGE: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\x21\xf9\x04\x01\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";

struct ReferenceReader;

impl ModelClient for ReferenceReader {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert!(request.tools.iter().any(|tool| tool.name == "read"));
        let (_, items) = request.context.current().unwrap();
        let reads = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let events = if reads.is_empty() {
            // The stub deliberately interprets the synthetic summary as path JSON.
            // Neither the file bodies nor database identities are supplied to it.
            let paths: Vec<String> =
                serde_json::from_str(request.context.summary().unwrap()).unwrap();
            paths
                .into_iter()
                .map(|path| {
                    assert!(Path::new(&path).is_absolute());
                    ModelEvent::ToolCall {
                        id: ToolCallId::new(),
                        name: "read".into(),
                        arguments: serde_json::json!({"path": path}).to_string(),
                    }
                })
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .collect::<Vec<_>>()
        } else {
            let recovered = reads
                .iter()
                .map(|call| match &call.result {
                    Ok(output) => {
                        let images = output
                            .attachments
                            .iter()
                            .filter_map(|content| match content {
                                Content::Image { media_type, data } => {
                                    Some(format!("image:{media_type}:{}bytes", data.len()))
                                }
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        format!("{}\n{images}", output.text)
                    }
                    Err(error) => format!("unavailable: {error}"),
                })
                .collect::<Vec<_>>()
                .join("\n");
            vec![
                ModelEvent::Text(format!("Continued from actual read results:\n{recovered}")),
                ModelEvent::Stop(StopReason::EndTurn),
            ]
        };
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

async fn seed_summary(
    data: &Path,
    workspace: &Path,
    references: &[&Path],
) -> (SessionId, TurnCursor) {
    let store = Store::open(data).await.unwrap();
    let session = store_root(&store, workspace).await;
    let mut saved = store.session(session).await.unwrap();
    let revision = saved.revision;
    saved.config = ash_agent::AgentConfig::new(
        ModelId::new("p/m"),
        Some(
            ash_agent::Profile::parse(
                "readback",
                "---\ndescription: Read summary file references\ntools: read\nskills: []\nmcp_servers: []\n---\nContinue using the referenced files.\n",
            )
            .unwrap(),
        ),
        None,
    );
    store.update_session(saved, revision).await.unwrap();
    let (_, covered) = stored_response(&store, session, "covered task").await;
    let branch = store.session(session).await.unwrap().selected_branch_id;
    summary(
        &store,
        branch,
        TurnCursor::EndOfTurn {
            turn_id: covered.id,
        },
        &serde_json::to_string(references).unwrap(),
    )
    .await;
    let TurnHead::Fixed { cursor: summary_id } = store.branch(branch).await.unwrap().head.unwrap()
    else {
        panic!("finished summary must have a fixed head")
    };
    store.close().await.unwrap();
    (session, summary_id)
}

fn assert_recovered_files((turn, items): &(Turn, Vec<Item>), text: &Path, image: &Path) {
    let calls = items
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::Tool {
                name,
                progress: ToolProgress::Finished { input, result },
                ..
            } => Some((name, input, result)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    let note = calls
        .iter()
        .find(|(_, input, _)| input["path"] == text.to_str().unwrap())
        .unwrap();
    let picture = calls
        .iter()
        .find(|(_, input, _)| input["path"] == image.to_str().unwrap())
        .unwrap();
    assert_eq!(note.0, "read");
    assert_eq!(note.2.as_ref().unwrap().text, NOTE);
    assert_eq!(picture.0, "read");
    assert_eq!(
        picture.2.as_ref().unwrap().attachments,
        vec![Content::Image {
            media_type: "image/gif".into(),
            data: IMAGE.to_vec().into(),
        }]
    );
    let answer = items
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::Message {
                source: ash_core::MessageSource::Assistant,
                content,
                ..
            } => Some(
                content
                    .iter()
                    .filter_map(|content| match content {
                        MessageContent::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect::<String>();
    assert!(answer.contains("Continued from actual read results:"));
    assert!(answer.contains(NOTE));
    assert!(answer.contains(&format!("image:image/gif:{}bytes", IMAGE.len())));
    assert!(matches!(
        &turn.state,
        TurnState::Finished {
            result: TurnResult::Stopped(StopReason::EndTurn),
            ..
        }
    ));
}

#[tokio::test]
async fn summary_file_references_reach_real_read_after_reopen_and_fork() {
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    // These external artifacts are owned for the test's lifetime, not permanent storage.
    let artifacts = tempfile::tempdir().unwrap();
    let text = artifacts.path().join("note.txt");
    let image = artifacts.path().join("pixel.gif");
    std::fs::write(&text, NOTE).unwrap();
    std::fs::write(&image, IMAGE).unwrap();
    let (session, summary_id) = seed_summary(data.path(), workspace.path(), &[&text, &image]).await;

    let app = open(data.path(), Arc::new(ReferenceReader)).await;
    send(
        &app,
        session,
        ItemId::new(),
        "read the referenced files".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(session).await.unwrap();
    let history = app.export_history(session).await.unwrap();
    assert_recovered_files(history.last().unwrap(), &text, &image);
    app.shutdown().await.unwrap();

    let app = open(data.path(), Arc::new(ReferenceReader)).await;
    let fork = BranchId::new();
    app.fork(
        session,
        fork,
        Some(summary_id),
        app.session(session).await.unwrap().session.revision,
    )
    .await
    .unwrap();
    app.followup(fork, ItemId::new(), "read them again".into(), None)
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    let history = app.export_history(session).await.unwrap();
    assert_recovered_files(history.last().unwrap(), &text, &image);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleted_summary_file_references_produce_errors_without_invented_contents() {
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let text = artifacts.path().join("deleted-note.txt");
    let image = artifacts.path().join("deleted-pixel.gif");
    std::fs::write(&text, NOTE).unwrap();
    std::fs::write(&image, IMAGE).unwrap();
    let (session, _) = seed_summary(data.path(), workspace.path(), &[&text, &image]).await;
    std::fs::remove_file(&text).unwrap();
    std::fs::remove_file(&image).unwrap();

    let app = open(data.path(), Arc::new(ReferenceReader)).await;
    send(
        &app,
        session,
        ItemId::new(),
        "read the referenced files".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(session).await.unwrap();
    let history = app.export_history(session).await.unwrap();
    let continued = history.last().unwrap();
    let calls = continued
        .1
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::Tool {
                name,
                progress: ToolProgress::Finished { input, result },
                ..
            } => Some((name, input, result)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    for ((name, input, result), path) in calls.into_iter().zip([&text, &image]) {
        assert_eq!(name, "read");
        assert_eq!(input["path"], path.to_str().unwrap());
        assert!(!result.as_ref().unwrap_err().is_empty());
    }
    let answer = continued
        .1
        .iter()
        .filter_map(|item| match &item.body {
            ItemBody::Message {
                source: ash_core::MessageSource::Assistant,
                content,
                ..
            } => Some(
                content
                    .iter()
                    .filter_map(|content| match content {
                        MessageContent::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect::<String>();
    assert!(answer.contains("Continued from actual read results:"));
    assert_eq!(answer.matches("unavailable:").count(), 2);
    assert!(!answer.contains(NOTE));
    assert!(!answer.contains("image:image/gif:"));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn compacting_the_first_image_exchange_preserves_original_history_and_fork_recovery() {
    const HANDOFF: &str = "The user supplied a one-pixel GIF; the original task is complete.";

    struct ImageCompactor {
        calls: AtomicUsize,
        image: Content,
    }
    impl ModelClient for ImageCompactor {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            assert!(call < 2, "unexpected model request after compaction");
            let (input, _) = request.context.current().unwrap();
            let images = input
                .content
                .iter()
                .filter(|content| matches!(content, Content::Image { .. }))
                .collect::<Vec<_>>();
            // Both the original execution and the summary must see the exact GIF,
            // not a path, an omission marker, or base64 serialized inside text.
            assert_eq!(images, vec![&self.image]);
            if call == 1 {
                assert!(request.tools.is_empty());
                assert!(request.context.history().is_empty());
            }
            let input_tokens = ash_core::estimate_request_tokens(request.view()) as u64;
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text(if call == 0 {
                    "answer".into()
                } else {
                    HANDOFF.into()
                })),
                Ok(ModelEvent::Usage(ash_core::ModelUsage {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(20),
                    complete: true,
                    ..Default::default()
                })),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }

    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let model = Arc::new(ImageCompactor {
        calls: AtomicUsize::new(0),
        image: Content::Image {
            media_type: "image/gif".into(),
            data: IMAGE.to_vec().into(),
        },
    });
    let app = open(data.path(), model.clone()).await;
    let session = root(&app, workspace.path()).await;
    let original = Input {
        content: vec![
            Content::Text("Inspect this original picture. ".repeat(2000)),
            model.image.clone(),
        ],
    };
    let input_id = ItemId::new();
    send(&app, session, input_id, original.clone(), None)
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    let before = app.export_history(session).await.unwrap();
    let (covered_turn, covered_items) = before.last().unwrap();
    let covered = TurnCursor::ThroughItem {
        turn_id: covered_turn.id,
        item_id: covered_items.last().unwrap().id,
    };
    let before_summary_cursor = TurnCursor::EndOfTurn {
        turn_id: covered_turn.id,
    };
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.compact(
        session,
        app.session(session).await.unwrap().session.revision,
    )
    .await
    .unwrap();
    assert_eq!(model.calls.load(Ordering::SeqCst), 2);
    let history = app.export_history(session).await.unwrap();
    let (summary_turn, summary_items) = history.last().unwrap();
    let summary_id = TurnCursor::EndOfTurn {
        turn_id: summary_turn.id,
    };
    let stored_summary = summary_items
        .iter()
        .find_map(|item| match &item.body {
            ItemBody::Summary {
                progress:
                    ItemSummary::Finished {
                        covered: actual,
                        text,
                        ..
                    },
            } if *actual == covered => Some(text),
            _ => None,
        })
        .unwrap();
    assert!(stored_summary.starts_with(HANDOFF));
    assert!(stored_summary.contains(r#"{"source":"final_answer","text":["answer"]}"#));
    assert!(
        !stored_summary.contains("Inspect this original picture"),
        "oversized user text should not be copied"
    );

    let input = app.item(input_id).await.unwrap();
    assert!(matches!(&input.body, ItemBody::Message { content, .. }
        if content == &vec![MessageContent::Text { text: "Inspect this original picture. ".repeat(2000) },
            MessageContent::Image { media_type: "image/gif".into(), data: IMAGE.to_vec().into(), alt: None }]));
    app.shutdown().await.unwrap();

    let store = Store::open(data.path()).await.unwrap();
    let compacted = load_context(&store, branch, None, "p/m", "openai", "m", 200000)
        .await
        .unwrap();
    assert_eq!(compacted.model.summary(), Some(stored_summary.as_str()));
    assert!(compacted.model.history().is_empty());
    let inherited = BranchId::new();
    store
        .fork(
            session,
            inherited,
            Some(summary_id),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    let before_summary = BranchId::new();
    store
        .fork(
            session,
            before_summary,
            Some(before_summary_cursor),
            store.session(session).await.unwrap().revision,
        )
        .await
        .unwrap();
    store.close().await.unwrap();

    let store = Store::open(data.path()).await.unwrap();
    let selected = store.session(session).await.unwrap().selected_branch_id;
    assert_eq!(selected, before_summary);
    let restored = load_context(&store, selected, None, "p/m", "openai", "m", 200000)
        .await
        .unwrap();
    assert_eq!(restored.model.summary(), None);
    assert_eq!(restored.model.history().len(), 1);
    assert_eq!(restored.model.history()[0].0.as_ref(), &original);
    for compacted_branch in [branch, inherited] {
        let restored = load_context(&store, compacted_branch, None, "p/m", "openai", "m", 200000)
            .await
            .unwrap();
        assert_eq!(restored.model.summary(), Some(stored_summary.as_str()));
        assert!(restored.model.history().is_empty());
    }
    store.close().await.unwrap();

    let app = open(data.path(), model).await;
    let input = app.item(input_id).await.unwrap();
    assert!(matches!(&input.body, ItemBody::Message { content, .. }
        if content == &vec![MessageContent::Text { text: "Inspect this original picture. ".repeat(2000) },
            MessageContent::Image { media_type: "image/gif".into(), data: IMAGE.to_vec().into(), alt: None }]));
    app.shutdown().await.unwrap();
}
