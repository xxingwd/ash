use super::*;
use ash_core::{Item, ModelContext};
use futures::StreamExt;
use std::{sync::Mutex, time::Duration};

struct PrefixModel {
    requests: Mutex<Vec<ModelContext>>,
    started: Notify,
    release: Arc<Notify>,
    resumed: Notify,
}

impl ModelClient for PrefixModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let call = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.context);
            requests.len()
        };
        match call {
            1 => {
                self.started.notify_one();
                let release = self.release.clone();
                Ok(Box::pin(
                    futures::stream::iter([Ok(ModelEvent::Text("before B".into()))])
                        .chain(futures::stream::once(async move {
                            release.notified().await;
                            Ok(ModelEvent::ToolCall {
                                id: ash_core::ToolCallId::new(),
                                name: "list_agents".into(),
                                arguments: "{}".into(),
                            })
                        }))
                        .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                            StopReason::EndTurn,
                        ))])),
                ))
            }
            2 => {
                self.resumed.notify_one();
                Ok(Box::pin(
                    futures::stream::iter([Ok(ModelEvent::Text("after B".into()))])
                        .chain(futures::stream::pending()),
                ))
            }
            _ => Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("revised answer".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ]))),
        }
    }
}

fn conversation_items(context: &ModelContext) -> Vec<String> {
    context
        .history()
        .iter()
        .map(|(input, items)| (input.as_ref(), items.as_slice()))
        .chain(context.current())
        .flat_map(|(input, items)| {
            std::iter::once(format!("input: {}", input.text())).chain(items.iter().filter_map(
                |item| match item.as_ref() {
                    Item::Input(input) => Some(format!("input: {}", input.text())),
                    Item::Text(text) => Some(format!("text: {text}")),
                    Item::ToolCall(call) => Some(format!("tool: {}", call.name)),
                    _ => None,
                },
            ))
        })
        .collect()
}

#[tokio::test]
async fn editing_a_live_received_input_preserves_its_prefix_in_reads_context_and_storage() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(PrefixModel {
            requests: Mutex::new(Vec::new()),
            started: Notify::new(),
            release: Arc::new(Notify::new()),
            resumed: Notify::new(),
        });
        let app = open(dir.path(), model.clone()).await;
        let session = root(&app, dir.path()).await;
        let original = app
            .session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id;
        let first = MessageId::new();
        app.followup(original, first, "A".into(), None)
            .await
            .unwrap();
        model.started.notified().await;
        let execution = app
            .session(session)
            .await
            .unwrap()
            .active_message_id
            .unwrap();
        let later = MessageId::new();
        app.steer(original, later, "B".into(), None).await.unwrap();
        model.release.notify_one();
        model.resumed.notified().await;
        // Starting the request precedes delivery of its streamed text to the runtime.
        loop {
            let snapshot = app.read_session(session).await.unwrap();
            if snapshot.messages.iter().any(|message| {
                message.id == execution
                    && message.parts.iter().any(|part| {
                        matches!(&part.body, crate::PartContent::Text { text } if text == "after B")
                    })
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(matches!(
            app.message(later).await.unwrap().delivery(),
            Some(Delivery::Consumed { .. })
        ));
        assert_eq!(
            app.session(session).await.unwrap().active_message_id,
            Some(execution)
        );

        let confirmed_execution = app.message(execution).await.unwrap();
        let confirmed_input = app.message(later).await.unwrap();
        let fork = BranchId::new();
        let revision = app.session(session).await.unwrap().session.revision;
        let changed = app.edit(session, later, fork, revision).await.unwrap();
        assert_eq!(changed.draft.unwrap().text(), "B");
        assert_eq!(app.session(session).await.unwrap().active_message_id, None);
        let preserved = app.export_history(session).await.unwrap();
        assert_eq!(preserved.len(), 2);
        assert_eq!(preserved[0].id, first);
        assert_eq!(preserved[0].input_content().text(), "A");
        let prefix = &preserved[1];
        assert_ne!(prefix.id, execution);
        assert_eq!(prefix.parent_id, Some(first));
        assert_eq!(prefix.branch_id, fork);
        assert_eq!(
            prefix
                .parts
                .iter()
                .filter_map(|part| match &part.body {
                    PartBody::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            ["before B"]
        );
        assert!(prefix.parts.iter().any(|part| matches!(
            &part.body,
            PartBody::Tool { name, progress: ToolProgress::Finished { result: Ok(_), .. }, .. }
                if name == "list_agents"
        )));
        assert!(!prefix.parts.iter().any(|part| matches!(
            &part.body, PartBody::Received { input_ids } if input_ids.contains(&later)
        )));
        assert!(!prefix.is_running());
        assert_eq!(prefix.result(), Some(&MessageResult::Preserved));
        assert_eq!(
            app.session(session).await.unwrap().last_result,
            Some(MessageResult::Preserved)
        );

        let snapshot = app.read_session(session).await.unwrap();
        assert_eq!(snapshot.messages, changed.snapshot.messages);
        assert_eq!(
            snapshot
                .messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>(),
            [first, prefix.id]
        );
        let public_prefix = snapshot.messages.last().unwrap();
        assert_eq!(public_prefix.as_ref(), &crate::MessageView::new(prefix));
        assert_eq!(public_prefix.overview.tool_count, 1);
        assert!(public_prefix.overview.user_receipts.is_empty());
        assert_eq!(
            public_prefix.overview.copy.as_ref().unwrap().part_id,
            prefix
                .parts
                .iter()
                .find(|part| matches!(
                    &part.body, PartBody::Text { text } if text == "before B"
                ))
                .unwrap()
                .id
        );
        assert!(public_prefix.overview.has_output);

        let revision = app.session(session).await.unwrap().session.revision;
        app.select_branch(session, original, revision)
            .await
            .unwrap();
        let old_history = app.export_history(session).await.unwrap();
        assert_eq!(old_history.last().unwrap().id, execution);
        let old_execution = old_history.last().unwrap();
        assert_eq!(old_execution.parts, confirmed_execution.parts);
        assert_eq!(app.message(later).await.unwrap(), confirmed_input);
        assert_eq!(
            old_execution
                .parts
                .iter()
                .filter_map(|part| match &part.body {
                    PartBody::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            // Cancellation discards the unconfirmed streaming tail, but leaves all
            // confirmed text, tool results and the received input on the source.
            ["before B"]
        );
        assert!(old_execution.parts.iter().any(|part| matches!(
            &part.body, PartBody::Received { input_ids } if input_ids == &[later]
        )));
        assert!(old_execution.parts.iter().any(|part| matches!(
            &part.body, PartBody::Tool { name, .. } if name == "list_agents"
        )));
        assert_eq!(
            app.message(later).await.unwrap().input_content().text(),
            "B"
        );
        let revision = app.session(session).await.unwrap().session.revision;
        app.select_branch(session, fork, revision).await.unwrap();

        app.followup(fork, MessageId::new(), "revised B".into(), None)
            .await
            .unwrap();
        app.drain(session).await.unwrap();
        {
            let requests = model.requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert_eq!(
                conversation_items(&requests[1]),
                [
                    "input: A",
                    "text: before B",
                    "tool: list_agents",
                    "input: B"
                ]
            );
            assert_eq!(
                conversation_items(&requests[2]),
                [
                    "input: A",
                    "text: before B",
                    "tool: list_agents",
                    "input: revised B"
                ]
            );
        }
        let before_reopen = app.export_history(session).await.unwrap();
        app.shutdown().await.unwrap();

        let app = open(dir.path(), Fake::new(false)).await;
        assert_eq!(
            app.session(session)
                .await
                .unwrap()
                .session
                .selected_branch_id,
            fork
        );
        let restored = app.export_history(session).await.unwrap();
        assert_eq!(restored, before_reopen);
        assert_eq!(&restored[..2], preserved.as_slice());
        let snapshot = app.read_session(session).await.unwrap();
        let restored_prefix = snapshot
            .messages
            .iter()
            .find(|message| message.id == prefix.id)
            .unwrap();
        assert_eq!(restored_prefix.as_ref(), public_prefix.as_ref());
        let revision = app.session(session).await.unwrap().session.revision;
        app.select_branch(session, original, revision)
            .await
            .unwrap();
        assert_eq!(app.export_history(session).await.unwrap(), old_history);
        app.shutdown().await.unwrap();
    })
    .await
    .expect("editing a received input must not hang");
}
