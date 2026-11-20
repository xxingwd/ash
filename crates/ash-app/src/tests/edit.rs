use super::*;
use ash_core::{ModelContext, ModelItem};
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
                    ModelItem::Input(input) => Some(format!("input: {}", input.text())),
                    ModelItem::Text(text) => Some(format!("text: {text}")),
                    ModelItem::ToolCall(call) => Some(format!("tool: {}", call.name)),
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
        let first = ItemId::new();
        app.followup(original, first, "A".into(), None).await.unwrap();
        model.started.notified().await;
        let execution = app.session(session).await.unwrap().active_turn_id.unwrap();
        let later = ItemId::new();
        app.steer(original, later, "B".into(), None).await.unwrap();
        model.release.notify_one();
        model.resumed.notified().await;
        loop {
            let snapshot = app.read_session(session).await.unwrap();
            if snapshot.items.iter().any(|item| item.turn_id == execution && matches!(&item.body,
                crate::ItemPreview::Message { source: crate::MessageSourcePreview::Assistant, content, .. }
                if content.iter().any(|content| matches!(content, crate::MessageContentView::Text { text, .. } if text == "after B")))) {
                break;
            }
            tokio::task::yield_now().await;
        }
        let confirmed_input = app.item(later).await.unwrap();
        assert_eq!(confirmed_input.turn_id, execution);
        assert_eq!(app.session(session).await.unwrap().active_turn_id, Some(execution));
        let fork = BranchId::new();
        let revision = app.session(session).await.unwrap().session.revision;
        let changed = app.edit(session, later, fork, revision).await.unwrap();
        assert_eq!(changed.draft.unwrap().text(), "B");
        assert_eq!(app.session(session).await.unwrap().active_turn_id, None);
        let preserved = app.export_history(session).await.unwrap();
        assert_eq!(preserved.len(), 1);
        let (turn, prefix) = &preserved[0];
        assert_eq!(turn.id, execution);
        assert_eq!(turn.branch_id, original);
        assert!(matches!(&turn.state, ash_core::TurnState::Finished { result: TurnResult::Cancelled, .. }));
        assert_eq!(prefix.first().unwrap().id, first);
        assert!(!prefix.iter().any(|item| item.id == later));
        assert!(prefix.iter().any(|item| matches!(&item.body,
            ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. }
            if content.iter().any(|part| matches!(part, ash_core::MessageContent::Text { text } if text == "before B")))));
        assert!(prefix.iter().any(|item| matches!(&item.body,
            ItemBody::Tool { name, progress: ToolProgress::Finished { result: Ok(_), .. }, .. } if name == "list_agents")));
        assert_eq!(app.session(session).await.unwrap().last_result, Some(TurnResult::Cancelled));
        let snapshot = app.read_session(session).await.unwrap();
        assert_eq!(snapshot.turns.iter().map(|turn| turn.id).collect::<Vec<_>>(), changed.snapshot.turns.iter().map(|turn| turn.id).collect::<Vec<_>>());
        assert_eq!(snapshot.items, changed.snapshot.items);
        assert_eq!(snapshot.turns.iter().map(|turn| turn.id).collect::<Vec<_>>(), [execution]);
        assert!(snapshot.turns[0].has_output);
        assert!(!snapshot.items.iter().any(|item| item.id == later));
        let revision = app.session(session).await.unwrap().session.revision;
        app.select_branch(session, original, revision).await.unwrap();
        let old_history = app.export_history(session).await.unwrap();
        assert_eq!(old_history.len(), 1);
        let (old_turn, old_items) = &old_history[0];
        assert_eq!(old_turn.id, execution);
        assert_eq!(app.item(later).await.unwrap(), confirmed_input);
        assert_eq!(&old_items[..prefix.len()], prefix.as_slice());
        assert!(old_items.iter().any(|item| item.id == later));
        assert!(old_items.iter().any(|item| matches!(&item.body, ItemBody::Tool { name, .. } if name == "list_agents")));
        assert!(!old_items.iter().any(|item| matches!(&item.body,
            ItemBody::Message { source: ash_core::MessageSource::Assistant, content, .. }
            if content.iter().any(|part| matches!(part, ash_core::MessageContent::Text { text } if text == "after B")))));
        let revision = app.session(session).await.unwrap().session.revision;
        app.select_branch(session, fork, revision).await.unwrap();
        app.followup(fork, ItemId::new(), "revised B".into(), None).await.unwrap();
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
        assert_eq!(&restored[..1], preserved.as_slice());
        let snapshot = app.read_session(session).await.unwrap();
        assert!(snapshot.turns.iter().any(|turn| turn.id == execution));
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
