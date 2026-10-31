use super::*;
use ash_core::{Content, MessageRef, PartId, ReplyMode};
use futures::StreamExt;

async fn fixture() -> (tempfile::TempDir, Store, Session, Session, MessageRef) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let parent = store_root(&store, dir.path()).await;
    let (_, execution) = stored_response(&store, parent, "source").await;
    let parent = store.session(parent).await.unwrap();
    let mut child = parent.clone();
    child.id = SessionId::new();
    child.parent_id = Some(parent.id);
    child.selected_branch_id = BranchId::new();
    child.name = "child".into();
    store.create_session(child.clone()).await.unwrap();
    (
        dir,
        store,
        parent,
        child,
        execution.reference(Some(PartId::new())),
    )
}

#[tokio::test]
async fn request_retries_and_completion_keep_one_result_with_attachments() {
    let (_dir, store, parent, child, source) = fixture().await;
    let id = MessageId::new();
    let submit = || {
        store.send_agent_request(
            child.selected_branch_id,
            id,
            "work".into(),
            source.clone(),
            None,
            ReplyMode::Async,
        )
    };
    assert!(submit().await.unwrap().1);
    assert!(!submit().await.unwrap().1);
    assert!(store
        .send_agent_request(
            child.selected_branch_id,
            id,
            "different".into(),
            source.clone(),
            None,
            ReplyMode::Async
        )
        .await
        .is_err());
    let (_, execution) = store
        .claim(child.selected_branch_id, Default::default())
        .await
        .unwrap()
        .unwrap();
    let image = Content::Image {
        media_type: "image/png".into(),
        data: vec![1, 2, 3].into(),
    };
    store
        .confirm(
            execution.id,
            vec![
                Part::text("progress"),
                Part::text("final"),
                Part::new(PartBody::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into(),
                    alt: None,
                }),
            ],
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    // Unrelated progress cannot satisfy a request's final-result identity.
    store
        .send(
            parent.selected_branch_id,
            MessageId::new(),
            "progress notification".into(),
            Some(source),
            None,
        )
        .await
        .unwrap();
    store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
            Vec::new(),
        )
        .await
        .unwrap();
    let request = store.agent_request(id).await.unwrap();
    let result = store.message(request.notification_id).await.unwrap();
    assert!(result.input_content().content.contains(&image));
    assert!(result.input_content().text().contains("final"));
    assert!(!result.input_content().text().contains("progress"));
    assert_eq!(result.reply_to.as_ref().unwrap().message_id, id);
    assert_eq!(request.execution_id, Some(execution.id));
    assert!(store
        .finish(
            execution.id,
            MessageResult::Stopped(StopReason::EndTurn),
            Usage::default(),
            Vec::new()
        )
        .await
        .is_err());
    assert_eq!(store.request_notifications().await.unwrap().len(), 1);
    assert_eq!(store.queued_count(parent.id).await.unwrap(), 2);
    store.close().await.unwrap();
}

#[tokio::test]
async fn finalization_and_result_enqueue_roll_back_together() {
    let (_dir, store, _parent, child, source) = fixture().await;
    let id = MessageId::new();
    store
        .send_agent_request(
            child.selected_branch_id,
            id,
            "work".into(),
            source,
            None,
            ReplyMode::Async,
        )
        .await
        .unwrap();
    let (_, execution) = store
        .claim(child.selected_branch_id, Default::default())
        .await
        .unwrap()
        .unwrap();
    let notification = store.agent_request(id).await.unwrap().notification_id;
    store.call(move |c| c.execute_batch(&format!("CREATE TRIGGER reject_result BEFORE INSERT ON messages WHEN NEW.id='{notification}' BEGIN SELECT RAISE(ABORT,'result failure'); END;")).map_err(|e|AshError::Storage(e.to_string()))).await.unwrap();
    assert!(store
        .finish(
            execution.id,
            MessageResult::Cancelled,
            Usage::default(),
            vec![crate::file_changes::StoredFileChange::record(
                "written.txt",
                None,
                ash_core::FileChangeStatus::Added,
                ash_core::FileChangeStats::Lines {
                    added: 1,
                    deleted: 0
                },
                Some("patch".into()),
            )]
        )
        .await
        .is_err());
    assert!(store
        .message(execution.id)
        .await
        .unwrap()
        .result()
        .is_none());
    assert!(store.agent_request(id).await.unwrap().result.is_none());
    assert!(store.message(execution.id).await.unwrap().changes.is_none());
    let count: i64 = store
        .call(|c| {
            c.query_row("SELECT count(*) FROM message_file_changes", [], |row| {
                row.get(0)
            })
            .map_err(|error| AshError::Storage(error.to_string()))
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
    store
        .call(|c| {
            c.execute_batch("DROP TRIGGER reject_result")
                .map_err(|e| AshError::Storage(e.to_string()))
        })
        .await
        .unwrap();
    store
        .finish(
            execution.id,
            MessageResult::Cancelled,
            Usage::default(),
            Vec::new(),
        )
        .await
        .unwrap();
    assert_eq!(store.request_notifications().await.unwrap().len(), 1);
    store.close().await.unwrap();
}

#[tokio::test]
async fn withdrawal_interruption_and_target_deletion_end_only_their_requests() {
    let (dir, store, parent, child, source) = fixture().await;
    let active = MessageId::new();
    let queued = MessageId::new();
    for id in [active, queued] {
        store
            .send_agent_request(
                child.selected_branch_id,
                id,
                "work".into(),
                source.clone(),
                None,
                ReplyMode::Sync,
            )
            .await
            .unwrap();
    }
    let (_, execution) = store
        .claim(child.selected_branch_id, Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(execution.parent_id, Some(active));
    assert_eq!(
        store.cancel_agent_request(queued).await.unwrap().result,
        Some(MessageResult::Cancelled)
    );
    assert!(store
        .message(execution.id)
        .await
        .unwrap()
        .result()
        .is_none());
    assert!(matches!(
        store.message(queued).await.unwrap().delivery(),
        Some(Delivery::Withdrawn { .. })
    ));
    store.close().await.unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(
        store.agent_request(active).await.unwrap().result,
        Some(MessageResult::Interrupted)
    );
    assert_eq!(store.request_notifications().await.unwrap().len(), 2);
    let pending = MessageId::new();
    store
        .send_agent_request(
            child.selected_branch_id,
            pending,
            "another".into(),
            source,
            None,
            ReplyMode::Async,
        )
        .await
        .unwrap();
    store.delete_session(child.id).await.unwrap();
    assert_eq!(
        store.agent_request(pending).await.unwrap().result,
        Some(MessageResult::Cancelled)
    );
    assert_eq!(store.request_notifications().await.unwrap().len(), 3);
    assert_eq!(store.queued_count(parent.id).await.unwrap(), 3);
    store.close().await.unwrap();
}

#[tokio::test]
async fn child_creation_and_initial_input_are_atomic_and_idempotent() {
    let (_dir, store, parent, mut child, source) = fixture().await;
    child.id = SessionId::new();
    child.selected_branch_id = BranchId::new();
    let id = MessageId::new();
    let spec = serde_json::json!({"message":"start"});
    let create = || {
        store.create_agent(
            child.clone(),
            source.clone(),
            spec.clone(),
            Some((id, "start".into(), None, ReplyMode::Async)),
        )
    };
    assert!(create().await.unwrap().2);
    assert!(!create().await.unwrap().2);
    assert_eq!(store.queued_count(child.id).await.unwrap(), 1);
    let other = SessionId::new();
    child.id = other;
    child.selected_branch_id = BranchId::new();
    // The same source tool Part cannot create a second child.
    assert!(store
        .create_agent(child.clone(), source.clone(), spec.clone(), None)
        .await
        .is_err());
    assert!(store.session(other).await.is_err());
    let source = MessageRef {
        part_id: Some(PartId::new()),
        ..source
    };
    // Existing request identity conflicts: insertion of the child must roll back.
    assert!(store
        .create_agent(
            child,
            source,
            spec,
            Some((id, "different".into(), None, ReplyMode::None))
        )
        .await
        .is_err());
    assert!(store.session(other).await.is_err());
    assert_eq!(
        store.sessions(None, Some(parent.id)).await.unwrap().len(),
        3
    );
    store.close().await.unwrap();
}

struct AsyncWorkflow {
    child: std::sync::Mutex<Option<SessionId>>,
    started: Arc<Notify>,
    request: MessageId,
    cancelled: bool,
    other: AtomicUsize,
    receipts: AtomicUsize,
}
impl ModelClient for AsyncWorkflow {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let text = input.text();
        let event = if text.contains("work") {
            let started = self.started.clone();
            return Ok(Box::pin(futures::stream::once(async move {
                started.notify_waiters();
                std::future::pending::<Result<ModelEvent, ProtocolError>>().await
            })));
        } else if text.contains("other") {
            self.other.fetch_add(1, Ordering::SeqCst);
            ModelEvent::Text("other completed".into())
        } else if text.contains("agent_result") {
            self.receipts.fetch_add(1, Ordering::SeqCst);
            ModelEvent::Text("result received".into())
        } else if calls.is_empty() {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "create_agent".into(),
                arguments: "{}".into(),
            }
        } else if calls.len() == 1 {
            let created: serde_json::Value =
                serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
            let child: SessionId = created["session_id"].as_str().unwrap().parse().unwrap();
            *self.child.lock().unwrap() = Some(child);
            ModelEvent::ToolCall {id:ash_core::ToolCallId::new(),name:"send_message".into(),arguments:serde_json::json!({"session_id":child,"request_id":self.request,"message":"work","reply_mode":"async"}).to_string()}
        } else if calls.len() == 2 && self.cancelled {
            let started = self.started.clone();
            let id = self.request;
            return Ok(Box::pin(
                futures::stream::once(async move {
                    // If the child is already streaming the harness releases this gate too.
                    started.notified().await;
                    Ok(ModelEvent::ToolCall {
                        id: ash_core::ToolCallId::new(),
                        name: "cancel_request".into(),
                        arguments: serde_json::json!({"request_id":id}).to_string(),
                    })
                })
                .chain(futures::stream::once(async {
                    Ok(ModelEvent::Stop(StopReason::EndTurn))
                })),
            ));
        } else {
            if self.cancelled {
                assert!(calls.last().unwrap().result.is_ok());
            }
            ModelEvent::Text("caller finished".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn cancelling_one_running_request_leaves_the_next_input_and_queue_running() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(AsyncWorkflow {
        child: Default::default(),
        started: Arc::new(Notify::new()),
        request: MessageId::new(),
        cancelled: true,
        other: AtomicUsize::new(0),
        receipts: AtomicUsize::new(0),
    });
    let app = open(dir.path(), model.clone()).await;
    let parent = root(&app, dir.path()).await;
    let started = model.started.notified();
    tokio::pin!(started);
    started.as_mut().enable();
    send(&app, parent, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), started)
        .await
        .unwrap();
    let child = model.child.lock().unwrap().unwrap();
    send(&app, child, MessageId::new(), "other".into(), None)
        .await
        .unwrap();
    model.started.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.other.load(Ordering::SeqCst), 1);
    assert_eq!(model.receipts.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.session(child).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_and_restart_keep_async_results_queued_until_resume() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(AsyncWorkflow {
        child: Default::default(),
        started: Arc::new(Notify::new()),
        request: MessageId::new(),
        cancelled: false,
        other: AtomicUsize::new(0),
        receipts: AtomicUsize::new(0),
    });
    let app = open(dir.path(), model.clone()).await;
    let parent = root(&app, dir.path()).await;
    let started = model.started.notified();
    tokio::pin!(started);
    started.as_mut().enable();
    send(&app, parent, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), started)
        .await
        .unwrap();
    app.stop(parent).await.unwrap();
    let view = app.session(parent).await.unwrap();
    assert_eq!(view.queued, 1);
    assert!(!view.dispatch_enabled);
    assert_eq!(model.receipts.load(Ordering::SeqCst), 0);
    app.shutdown().await.unwrap();
    let app = open(dir.path(), model.clone()).await;
    assert_eq!(app.session(parent).await.unwrap().queued, 1);
    assert!(!app.session(parent).await.unwrap().dispatch_enabled);
    app.resume(parent).await.unwrap();
    app.drain(parent).await.unwrap();
    assert_eq!(model.receipts.load(Ordering::SeqCst), 1);
    app.shutdown().await.unwrap();
}

struct AuthorityModel {
    parent: std::sync::Mutex<Option<SessionId>>,
    request: MessageId,
}
impl ModelClient for AuthorityModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let call = |name: &str, args: serde_json::Value| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::new(),
            name: name.into(),
            arguments: args.to_string(),
        };
        let events = if input.text().contains("authority-child") {
            if calls.is_empty() {
                vec![
                    call(
                        "send_message",
                        serde_json::json!({"session_id":*self.parent.lock().unwrap(),"message":"forbidden sync up","reply_mode":"sync"}),
                    ),
                    call(
                        "cancel_request",
                        serde_json::json!({"request_id":self.request}),
                    ),
                ]
            } else {
                assert_eq!(calls.len(), 2);
                for call in &calls {
                    assert!(call.result.as_ref().unwrap_err().contains("forbidden"));
                }
                vec![ModelEvent::Text("authority checked".into())]
            }
        } else if calls.is_empty() {
            *self.parent.lock().unwrap() = request.session_id;
            vec![call("create_agent", serde_json::json!({}))]
        } else if calls.len() == 1 {
            let created: serde_json::Value =
                serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
            vec![call(
                "send_message",
                serde_json::json!({"session_id":created["session_id"],"request_id":self.request,"message":"authority-child","reply_mode":"sync"}),
            )]
        } else {
            assert!(calls[1].result.as_ref().unwrap().messages[0]
                .input
                .text()
                .contains("authority checked"));
            vec![ModelEvent::Text("done".into())]
        };
        Ok(Box::pin(futures::stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}
#[tokio::test]
async fn children_cannot_sync_upward_or_cancel_their_callers_request() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(
        dir.path(),
        Arc::new(AuthorityModel {
            parent: Default::default(),
            request: MessageId::new(),
        }),
    )
    .await;
    let parent = root(&app, dir.path()).await;
    send(&app, parent, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(parent).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    assert_eq!(app.session(parent).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
}

struct SyncCancelled(Arc<Notify>);
impl ModelClient for SyncCancelled {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let text = request.context.current().unwrap().0.text();
        if text.contains("blocked child") {
            let started = self.0.clone();
            return Ok(Box::pin(futures::stream::once(async move {
                started.notify_one();
                std::future::pending::<Result<ModelEvent, ProtocolError>>().await
            })));
        }
        let event = if text.contains("agent_result") {
            ModelEvent::Text("durable cancellation result".into())
        } else {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "create_agent".into(),
                arguments: serde_json::json!({"message":"blocked child","reply_mode":"sync"})
                    .to_string(),
            }
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
#[tokio::test]
async fn cancelling_the_sync_caller_cancels_its_child_request_and_releases_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let started = Arc::new(Notify::new());
    let app = open(dir.path(), Arc::new(SyncCancelled(started.clone()))).await;
    let parent = root(&app, dir.path()).await;
    send(&app, parent, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let execution = app
        .session(parent)
        .await
        .unwrap()
        .active_message_id
        .unwrap();
    app.cancel(parent, execution).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.message(execution).await.unwrap().result(),
        Some(&MessageResult::Cancelled)
    );
    let sessions = app.sessions(None, Some(parent)).await.unwrap();
    let child = sessions
        .iter()
        .find(|session| session.session.parent_id == Some(parent))
        .unwrap();
    assert_eq!(child.last_result, Some(MessageResult::Cancelled));
    assert_eq!(app.session(parent).await.unwrap().queued, 0);
    assert!(app
        .read_session(parent)
        .await
        .unwrap()
        .messages
        .iter()
        .any(|message| message.parts.iter().any(
            |part| matches!(&part.body,PartBody::Text {text} if text=="durable cancellation result")
        )));
    app.shutdown().await.unwrap();
}

struct GeneratedCreation {
    child_calls: AtomicUsize,
}

#[tokio::test]
async fn creation_retries_reuse_host_generated_ids_and_reject_changed_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let model = Fake::new(true);
    let app = open(dir.path(), model.clone()).await;
    let parent = root(&app, dir.path()).await;
    send(&app, parent, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    model.started.notified().await;
    let execution = app
        .session(parent)
        .await
        .unwrap()
        .active_message_id
        .unwrap();

    for value in [serde_json::json!({}), serde_json::json!({"message":"work"})] {
        let context = ash_core::ToolContext {
            session_id: parent,
            message_id: execution,
            part_id: PartId::new(),
            cancellation: Default::default(),
            deadline: None,
        };
        let create = |args| {
            let context = context.clone();
            app.call(false, 0, |reply| crate::runtime::Command::Tool {
                context,
                name: "create_agent",
                args,
                reply,
            })
        };
        let first = create(value.clone()).await.unwrap();
        let repeated = create(value.clone()).await.unwrap();
        assert_eq!(first, repeated);
        let child: SessionId = serde_json::from_str::<serde_json::Value>(&first.text).unwrap()
            ["session_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            app.session(child).await.unwrap().session.parent_id,
            Some(parent)
        );
        let mut changed = value;
        changed["profile"] = "review".into();
        assert!(matches!(
            create(changed).await,
            Err(AshError::App(AppError::Conflict))
        ));
    }
    assert_eq!(app.sessions(None, Some(parent)).await.unwrap().len(), 3);
    app.shutdown().await.unwrap();
}
impl ModelClient for GeneratedCreation {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let event = if input.text().contains("idempotent child") {
            self.child_calls.fetch_add(1, Ordering::SeqCst);
            ModelEvent::Text("child result".into())
        } else if calls.is_empty() {
            ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "create_agent".into(),
                arguments: serde_json::json!({"message":"idempotent child"}).to_string(),
            }
        } else {
            let output: serde_json::Value =
                serde_json::from_str(&calls[0].result.as_ref().unwrap().text).unwrap();
            output["session_id"]
                .as_str()
                .unwrap()
                .parse::<SessionId>()
                .unwrap();
            output["request_id"]
                .as_str()
                .unwrap()
                .parse::<MessageId>()
                .unwrap();
            ModelEvent::Text("generated ids confirmed".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
#[tokio::test]
async fn creation_returns_generated_identities_without_input_ids() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(GeneratedCreation {
        child_calls: AtomicUsize::new(0),
    });
    let app = open(dir.path(), model.clone()).await;
    let parent = root(&app, dir.path()).await;
    send(&app, parent, MessageId::new(), "start".into(), None)
        .await
        .unwrap();
    app.drain(parent).await.unwrap();
    assert_eq!(app.sessions(None, Some(parent)).await.unwrap().len(), 2);
    assert_eq!(model.child_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.session(parent).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
    app.shutdown().await.unwrap();
}

struct SyncReturnWithQueuedInputs {
    request: std::sync::Mutex<Option<MessageId>>,
    child_started: Arc<Notify>,
    release_child: Arc<Notify>,
    returned: Arc<Notify>,
    release_parent: Arc<Notify>,
    child_calls: AtomicUsize,
    ordinary_inputs: std::sync::Mutex<Vec<String>>,
}
impl ModelClient for SyncReturnWithQueuedInputs {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let calls = items
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        let text = input.text();
        let event = match text.as_str() {
            text if text.contains("child work") => {
                self.child_calls.fetch_add(1, Ordering::SeqCst);
                let started = self.child_started.clone();
                let release = self.release_child.clone();
                return Ok(Box::pin(
                    futures::stream::once(async move {
                        started.notify_one();
                        release.notified().await;
                        Ok(ModelEvent::Text("exact child result".into()))
                    })
                    .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                        StopReason::EndTurn,
                    ))])),
                ));
            }
            "ordinary first" | "ordinary second" => {
                assert!(calls.is_empty());
                self.ordinary_inputs.lock().unwrap().push(text);
                ModelEvent::Text("ordinary input handled".into())
            }
            "start sync" if calls.is_empty() => ModelEvent::ToolCall {
                id: ash_core::ToolCallId::new(),
                name: "create_agent".into(),
                arguments: serde_json::json!({
                    "message":"child work","reply_mode":"sync"
                })
                .to_string(),
            },
            "start sync" if calls.len() == 1 => {
                let output = calls[0].result.as_ref().unwrap();
                assert_eq!(output.messages.len(), 1);
                assert!(output.messages[0]
                    .input
                    .text()
                    .contains("exact child result"));
                let created = output.messages[0].session_id;
                let request_id: MessageId = serde_json::from_str::<serde_json::Value>(&output.text)
                    .unwrap()["request_id"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap();
                *self.request.lock().unwrap() = Some(request_id);
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::new(),
                    name: "send_message".into(),
                    arguments: serde_json::json!({
                        "session_id":created,"request_id":request_id,
                        "message":"child work","reply_mode":"sync"
                    })
                    .to_string(),
                }
            }
            "start sync" => {
                assert_eq!(calls.len(), 2);
                let original = calls[0].result.as_ref().unwrap();
                let retried = calls[1].result.as_ref().unwrap();
                assert_eq!(original.text, retried.text);
                assert!(retried.messages.is_empty());
                let returned = self.returned.clone();
                let release = self.release_parent.clone();
                return Ok(Box::pin(
                    futures::stream::once(async move {
                        returned.notify_one();
                        release.notified().await;
                        Ok(ModelEvent::Text("parent finished".into()))
                    })
                    .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                        StopReason::EndTurn,
                    ))])),
                ));
            }
            _ => panic!("unexpected input (including duplicate result): {text}"),
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn sync_returns_past_older_ordinary_inputs_without_consuming_or_reordering_them() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(SyncReturnWithQueuedInputs {
        request: std::sync::Mutex::new(None),
        child_started: Arc::new(Notify::new()),
        release_child: Arc::new(Notify::new()),
        returned: Arc::new(Notify::new()),
        release_parent: Arc::new(Notify::new()),
        child_calls: AtomicUsize::new(0),
        ordinary_inputs: Default::default(),
    });
    let app = open(dir.path(), model.clone()).await;
    let parent = root(&app, dir.path()).await;
    send(&app, parent, MessageId::new(), "start sync".into(), None)
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        model.child_started.notified(),
    )
    .await
    .unwrap();
    let first = MessageId::new();
    let second = MessageId::new();
    send(&app, parent, first, "ordinary first".into(), None)
        .await
        .unwrap();
    send(&app, parent, second, "ordinary second".into(), None)
        .await
        .unwrap();
    let queued_first = app.message(first).await.unwrap();
    let queued_second = app.message(second).await.unwrap();
    model.release_child.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), model.returned.notified())
        .await
        .unwrap();

    // Both sync calls have returned and committed, although ordinary inputs are
    // older than the result notification and cannot run until the parent ends.
    assert_eq!(app.message(first).await.unwrap(), queued_first);
    assert_eq!(app.message(second).await.unwrap(), queued_second);
    assert!(queued_first.is_pending());
    assert!(queued_second.is_pending());
    assert_eq!(app.session(parent).await.unwrap().queued, 2);
    assert!(model.ordinary_inputs.lock().unwrap().is_empty());
    let snapshot = app.read_session(parent).await.unwrap();
    let results = snapshot
        .messages
        .iter()
        .filter(|message| {
            message
                .reply_to
                .as_ref()
                .is_some_and(|r| Some(r.message_id) == *model.request.lock().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    assert!(matches!(
        results[0].delivery(),
        Some(Delivery::Consumed { .. })
    ));
    assert!(queued_second.queue_order() < results[0].queue_order());

    model.release_parent.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), app.drain(parent))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        *model.ordinary_inputs.lock().unwrap(),
        ["ordinary first", "ordinary second"]
    );
    assert_eq!(model.child_calls.load(Ordering::SeqCst), 1);
    assert_eq!(app.session(parent).await.unwrap().queued, 0);
    assert!(matches!(
        app.message(first).await.unwrap().delivery(),
        Some(Delivery::Claimed { .. })
    ));
    assert!(matches!(
        app.message(second).await.unwrap().delivery(),
        Some(Delivery::Claimed { .. })
    ));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovered_sync_results_without_a_waiting_tool_follow_ordinary_fifo() {
    let (dir, store, parent, child, source) = fixture().await;
    let ordinary = MessageId::new();
    store
        .send(
            parent.selected_branch_id,
            ordinary,
            "older input".into(),
            None,
            None,
        )
        .await
        .unwrap();
    let request = MessageId::new();
    store
        .send_agent_request(
            child.selected_branch_id,
            request,
            "interrupted work".into(),
            source,
            None,
            ReplyMode::Sync,
        )
        .await
        .unwrap();
    store
        .claim(child.selected_branch_id, Default::default())
        .await
        .unwrap()
        .unwrap();
    store.close().await.unwrap();

    let store = Store::open(dir.path()).await.unwrap();
    let result = store.agent_request(request).await.unwrap();
    assert_eq!(result.result, Some(MessageResult::Interrupted));
    assert!(store
        .message(result.notification_id)
        .await
        .unwrap()
        .is_pending());
    let (claimed, execution) = store
        .claim(parent.selected_branch_id, Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, ordinary);
    assert!(store
        .message(result.notification_id)
        .await
        .unwrap()
        .is_pending());
    store
        .finish(
            execution.id,
            MessageResult::Cancelled,
            Usage::default(),
            vec![],
        )
        .await
        .unwrap();
    let (claimed, _) = store
        .claim(parent.selected_branch_id, Default::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, result.notification_id);
    assert!(store.request_notifications().await.unwrap().is_empty());
    store.close().await.unwrap();
}
