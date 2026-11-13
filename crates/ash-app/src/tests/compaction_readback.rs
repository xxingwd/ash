//! Deterministic plumbing coverage, not a test of an LLM understanding references.
//! The summary is synthetic; original image history is never compacted away here.
use super::*;
use ash_core::{Content, ModelId, ToolCallId};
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
) -> (SessionId, MessageId) {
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
        covered.id,
        &serde_json::to_string(references).unwrap(),
    )
    .await;
    let summary_id = store.branch(branch).await.unwrap().head_message_id.unwrap();
    store.close().await.unwrap();
    (session, summary_id)
}

fn assert_recovered_files(message: &Message, text: &Path, image: &Path) {
    let calls = message
        .parts
        .iter()
        .filter_map(Part::tool_call)
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    let note = calls
        .iter()
        .find(|call| call.arguments["path"] == text.to_str().unwrap())
        .unwrap();
    let picture = calls
        .iter()
        .find(|call| call.arguments["path"] == image.to_str().unwrap())
        .unwrap();
    assert_eq!(note.name, "read");
    assert_eq!(note.result.as_ref().unwrap().text, NOTE);
    assert_eq!(picture.name, "read");
    assert_eq!(
        picture.result.as_ref().unwrap().attachments,
        vec![Content::Image {
            media_type: "image/gif".into(),
            data: IMAGE.to_vec().into(),
        }]
    );
    let answer = message
        .parts
        .iter()
        .filter_map(|part| match &part.body {
            PartBody::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert!(answer.contains("Continued from actual read results:"));
    assert!(answer.contains(NOTE));
    assert!(answer.contains(&format!("image:image/gif:{}bytes", IMAGE.len())));
    assert_eq!(
        message.result(),
        Some(&MessageResult::Stopped(StopReason::EndTurn))
    );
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
        MessageId::new(),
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
    app.followup(fork, MessageId::new(), "read them again".into(), None)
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
        MessageId::new(),
        "read the referenced files".into(),
        None,
    )
    .await
    .unwrap();
    app.drain(session).await.unwrap();
    let history = app.export_history(session).await.unwrap();
    let continued = history.last().unwrap();
    let calls = continued
        .parts
        .iter()
        .filter_map(Part::tool_call)
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    for (call, path) in calls.into_iter().zip([&text, &image]) {
        assert_eq!(call.name, "read");
        assert_eq!(call.arguments["path"], path.to_str().unwrap());
        assert!(!call.result.as_ref().unwrap_err().is_empty());
    }
    let answer = continued
        .parts
        .iter()
        .filter_map(|part| match &part.body {
            PartBody::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert!(answer.contains("Continued from actual read results:"));
    assert_eq!(answer.matches("unavailable:").count(), 2);
    assert!(!answer.contains(NOTE));
    assert!(!answer.contains("image:image/gif:"));
    app.shutdown().await.unwrap();
}
