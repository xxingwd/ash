use super::{root, send};
use crate::{
    AgentProfile, AgentState, AgentTask, App, AppConfig, CreateAgent, Models, OperationId,
    WaitAgents, WaitReason,
};
use ash_core::{
    AppError, AshError, CancellationToken, InputMode, InputOrigin, MessageId, ModelClient,
    ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::sync::Notify;

#[derive(Default)]
struct Gate {
    hold: AtomicBool,
    calls: AtomicUsize,
    started: Notify,
    release: Arc<Notify>,
}
impl ModelClient for Gate {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let hold = self.hold.load(Ordering::SeqCst);
        let release = self.release.clone();
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if hold {
                    release.notified().await;
                }
                Ok(ModelEvent::Text("finished".into()))
            })
            .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                StopReason::EndTurn,
            ))])),
        ))
    }
}
fn models(gate: Arc<Gate>) -> Arc<Models> {
    Arc::new(Models::from_config(serde_json::from_value(json!({"providers":{"p":{"api_key":"test","models":{
        "m":{"protocol":"openai","context_window":200000}, "other":{"protocol":"openai","context_window":200000}
    }}}})).unwrap()).unwrap().with_client("p/m", gate.clone()).unwrap().with_client("p/other", gate).unwrap())
}
fn config(path: &Path) -> AppConfig {
    AppConfig {
        data_dir: path.into(),
        ..Default::default()
    }
}
async fn fixture() -> (tempfile::TempDir, Arc<App>, Arc<Gate>, SessionId, MessageId) {
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new(Gate::default());
    let app = Arc::new(
        App::open(config(dir.path()), models(gate.clone()))
            .await
            .unwrap(),
    );
    let owner = root(&app, dir.path()).await;
    let source = MessageId::new();
    send(&app, owner, source, "original request".into(), None)
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    gate.started.notified().await;
    (dir, app, gate, owner, source)
}
fn create(text: &str) -> CreateAgent {
    CreateAgent {
        name: "reviewer".into(),
        input: text.into(),
        profile: Some(AgentProfile::Review),
        request_id: None,
    }
}
fn task(text: &str) -> AgentTask {
    AgentTask {
        input: text.into(),
        request_id: None,
    }
}
fn wait(target: SessionId) -> WaitAgents {
    WaitAgents {
        agent_ids: Some(vec![target]),
        timeout: Some(30),
    }
}
fn db(path: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path.join("ash.sqlite3")).unwrap()
}

#[tokio::test]
async fn host_creation_is_atomic_provenanced_and_replays_across_defaults_restart_and_target_deletion(
) {
    let (dir, app, gate, owner, source) = fixture().await;
    let host = app.collaboration(owner, source).await.unwrap();
    let operation = OperationId::new();
    let request = create("review this");
    let receipt = host.create(operation, request.clone()).await.unwrap();
    app.drain(owner).await.unwrap();
    let input = app.message(receipt.message_id).await.unwrap();
    assert_eq!(input.input_mode(), Some(InputMode::Followup));
    assert!(
        matches!(input.origin(), Some(InputOrigin::Agent { source: actual }) if actual.session_id == owner && actual.message_id == source && actual.part_id.is_none())
    );
    assert_eq!(
        app.session(receipt.agent_id)
            .await
            .unwrap()
            .session
            .parent_id,
        Some(owner)
    );
    assert_eq!(
        host.create(operation, request.clone()).await.unwrap(),
        receipt
    );
    let mut changed_profile = request.clone();
    changed_profile.profile = Some(AgentProfile::Explore);
    assert!(matches!(
        host.create(operation, changed_profile).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let mut changed_route = request.clone();
    changed_route.request_id = Some(MessageId::new());
    assert!(matches!(
        host.create(operation, changed_route).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        host.create(operation, create("different")).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        host.inject(operation, receipt.agent_id, "wrong kind".into())
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    app.set_default_model("p/other".into()).await.unwrap();
    assert_eq!(
        host.create(operation, request.clone()).await.unwrap(),
        receipt
    );
    let saved: (Option<String>, Option<String>) = db(dir.path())
        .query_row(
            "SELECT source_part,source_operation FROM agent_creations WHERE session_id=?1",
            [receipt.agent_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(saved, (None, Some(operation.0.to_string())));
    let calls = gate.calls.load(Ordering::SeqCst);
    app.shutdown().await.unwrap();
    let reopened = Arc::new(
        App::open(config(dir.path()), models(gate.clone()))
            .await
            .unwrap(),
    );
    let host = reopened.collaboration(owner, source).await.unwrap();
    assert_eq!(
        host.create(operation, request.clone()).await.unwrap(),
        receipt
    );
    assert!(
        !reopened
            .session(receipt.agent_id)
            .await
            .unwrap()
            .dispatch_enabled
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), calls);
    assert_eq!(
        reopened
            .session(receipt.agent_id)
            .await
            .unwrap()
            .session
            .config
            .model
            .as_str(),
        "p/m"
    );
    let revision = reopened
        .session(receipt.agent_id)
        .await
        .unwrap()
        .session
        .revision;
    reopened
        .delete_session(receipt.agent_id, revision)
        .await
        .unwrap();
    assert_eq!(host.create(operation, request).await.unwrap(), receipt);
    assert!(matches!(
        reopened.session(receipt.agent_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    let revision = reopened.session(owner).await.unwrap().session.revision;
    reopened.delete_session(owner, revision).await.unwrap();
    assert_eq!(
        db(dir.path())
            .query_row("SELECT count(*) FROM host_operations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(host.list().await.is_err());
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn host_deliveries_replay_original_branch_and_bind_source_mode_target_and_input() {
    let (dir, app, _, owner, source) = fixture().await;
    let host = app.collaboration(owner, source).await.unwrap();
    let child = host
        .create(OperationId::new(), create("initial"))
        .await
        .unwrap()
        .agent_id;
    app.drain(owner).await.unwrap();
    let operation = OperationId::new();
    let receipt = host
        .inject(operation, child, "progress".into())
        .await
        .unwrap();
    assert_eq!(
        app.message(receipt.message_id).await.unwrap().input_mode(),
        Some(InputMode::Inject)
    );
    assert!(app
        .session(child)
        .await
        .unwrap()
        .active_message_id
        .is_none());
    let original = app.session(child).await.unwrap().session.selected_branch_id;
    let branch = ash_core::BranchId::new();
    let revision = app.session(child).await.unwrap().session.revision;
    app.fork(child, branch, None, revision).await.unwrap();
    assert_ne!(
        app.session(child).await.unwrap().session.selected_branch_id,
        original
    );
    assert_eq!(
        host.inject(operation, child, "progress".into())
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(
        app.message(receipt.message_id).await.unwrap().branch_id,
        original
    );
    assert!(matches!(
        host.followup(operation, child, task("progress")).await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert!(matches!(
        host.inject(operation, child, "changed".into()).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let source2 = MessageId::new();
    send(&app, owner, source2, "another accepted input".into(), None)
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    let other = app.collaboration(owner, source2).await.unwrap();
    assert!(matches!(
        other.inject(operation, child, "progress".into()).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let next = host
        .followup(OperationId::new(), child, task("new task"))
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    assert_eq!(
        app.message(next.message_id).await.unwrap().branch_id,
        branch
    );
    assert_eq!(
        db(dir.path())
            .query_row(
                "SELECT count(*) FROM host_operations WHERE owner_session=?1",
                [owner.to_string()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        3
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn host_sources_and_relationships_do_not_grant_tool_or_unrelated_session_permissions() {
    let (dir, app, _, owner, source) = fixture().await;
    let host = app.collaboration(owner, source).await.unwrap();
    let child = host
        .create(OperationId::new(), create("child"))
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    let stranger = root(&app, dir.path()).await;
    assert!(app.collaboration(stranger, source).await.is_err());
    assert!(app.collaboration(owner, MessageId::new()).await.is_err());
    let assistant = app
        .read_session(owner)
        .await
        .unwrap()
        .messages
        .into_iter()
        .find(|message| message.role() == ash_core::Role::Assistant)
        .unwrap()
        .id;
    assert!(app.collaboration(owner, assistant).await.is_err());
    assert!(matches!(
        host.inject(OperationId::new(), stranger, "forbidden".into())
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        host.interrupt(OperationId::new(), stranger).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        host.wait(wait(stranger), CancellationToken::new()).await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let child_host = app
        .collaboration(child.agent_id, child.message_id)
        .await
        .unwrap();
    assert!(matches!(
        child_host
            .create(OperationId::new(), create("grandchild"))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        child_host
            .followup(OperationId::new(), owner, task("upward task"))
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    child_host
        .inject(OperationId::new(), owner, "progress upward".into())
        .await
        .unwrap();
    let listed = child_host.list().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed
        .iter()
        .all(|view| [owner, child.agent_id].contains(&view.session.id)));
    app.stop(owner).await.unwrap();
    assert!(matches!(
        host.create(OperationId::new(), create("cannot unpause"))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(matches!(
        host.followup(OperationId::new(), child.agent_id, task("cannot unpause"))
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(!app.session(owner).await.unwrap().dispatch_enabled);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn host_interrupt_waits_for_cleanup_and_replay_does_not_cancel_a_new_execution() {
    let (_dir, app, gate, owner, source) = fixture().await;
    gate.hold.store(true, Ordering::SeqCst);
    let host = app.collaboration(owner, source).await.unwrap();
    let child = host
        .create(OperationId::new(), create("hold"))
        .await
        .unwrap();
    gate.started.notified().await;
    let operation = OperationId::new();
    host.interrupt(operation, child.agent_id).await.unwrap();
    assert!(app
        .session(child.agent_id)
        .await
        .unwrap()
        .active_message_id
        .is_none());
    assert_eq!(
        app.session(child.agent_id).await.unwrap().last_result,
        Some(ash_core::MessageResult::Cancelled)
    );
    host.followup(
        OperationId::new(),
        child.agent_id,
        task("new held execution"),
    )
    .await
    .unwrap();
    gate.started.notified().await;
    let active = app.session(child.agent_id).await.unwrap().active_message_id;
    host.interrupt(operation, child.agent_id).await.unwrap();
    assert_eq!(
        app.session(child.agent_id).await.unwrap().active_message_id,
        active
    );
    assert!(active.is_some());
    gate.release.notify_one();
    app.drain(owner).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn host_wait_is_typed_cancellable_bounded_and_never_cancels_targets() {
    let (_dir, app, gate, owner, source) = fixture().await;
    gate.hold.store(true, Ordering::SeqCst);
    let host = app.collaboration(owner, source).await.unwrap();
    assert_eq!(
        host.wait(WaitAgents::default(), CancellationToken::new())
            .await
            .unwrap()
            .reason,
        WaitReason::NoTargets
    );
    for timeout in [0, 301] {
        assert!(host
            .wait(
                WaitAgents {
                    agent_ids: None,
                    timeout: Some(timeout)
                },
                CancellationToken::new()
            )
            .await
            .is_err());
    }
    let child = host
        .create(OperationId::new(), create("hold"))
        .await
        .unwrap()
        .agent_id;
    gate.started.notified().await;
    assert!(host
        .wait(
            WaitAgents {
                agent_ids: Some(vec![child, child]),
                timeout: None
            },
            CancellationToken::new()
        )
        .await
        .is_err());
    let cancel = CancellationToken::new();
    let waiting_app = app.clone();
    let waiting_cancel = cancel.clone();
    let waiting = tokio::spawn(async move {
        waiting_app
            .collaboration(owner, source)
            .await
            .unwrap()
            .wait(wait(child), waiting_cancel)
            .await
    });
    tokio::task::yield_now().await;
    cancel.cancel();
    assert!(matches!(waiting.await.unwrap(), Err(AshError::Cancelled)));
    assert!(app
        .session(child)
        .await
        .unwrap()
        .active_message_id
        .is_some());
    let timeout = host
        .wait(
            WaitAgents {
                agent_ids: Some(vec![child]),
                timeout: Some(1),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(timeout.reason, WaitReason::TimedOut);
    assert_eq!(timeout.agents[0].state, AgentState::Running);
    host.interrupt(OperationId::new(), child).await.unwrap();
    assert_eq!(
        host.wait(wait(child), CancellationToken::new())
            .await
            .unwrap()
            .reason,
        WaitReason::TargetReady
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_owner_and_shutdown_finish_pending_host_waits() {
    for shutdown in [false, true] {
        let (_dir, app, gate, owner, source) = fixture().await;
        gate.hold.store(true, Ordering::SeqCst);
        let child = app
            .collaboration(owner, source)
            .await
            .unwrap()
            .create(OperationId::new(), create("hold"))
            .await
            .unwrap()
            .agent_id;
        gate.started.notified().await;
        let waiting_app = app.clone();
        let waiting = tokio::spawn(async move {
            waiting_app
                .collaboration(owner, source)
                .await
                .unwrap()
                .wait(wait(child), CancellationToken::new())
                .await
        });
        tokio::task::yield_now().await;
        if shutdown {
            app.shutdown().await.unwrap();
        } else {
            let revision = app.session(owner).await.unwrap().session.revision;
            app.delete_session(owner, revision).await.unwrap();
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        if !shutdown {
            app.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn operation_ledger_failure_rolls_back_creation_input_and_delivery() {
    let (dir, app, _, owner, source) = fixture().await;
    let host = app.collaboration(owner, source).await.unwrap();
    let operation = OperationId::new();
    db(dir.path()).execute_batch("CREATE TRIGGER reject_operation BEFORE INSERT ON host_operations BEGIN SELECT RAISE(ABORT,'injected ledger failure'); END;").unwrap();
    assert!(host
        .create(operation, create("atomic child"))
        .await
        .is_err());
    assert_eq!(app.sessions(None, Some(owner)).await.unwrap().len(), 1);
    assert_eq!(
        db(dir.path())
            .query_row("SELECT count(*) FROM agent_creations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db(dir.path())
            .query_row("SELECT count(*) FROM host_operations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db(dir.path())
        .execute_batch("DROP TRIGGER reject_operation")
        .unwrap();
    let child = host
        .create(operation, create("atomic child"))
        .await
        .unwrap()
        .agent_id;
    app.drain(owner).await.unwrap();
    let before = app.session(child).await.unwrap().session.revision;
    let count = db(dir.path())
        .query_row(
            "SELECT count(*) FROM messages WHERE session_id=?1",
            [child.to_string()],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    db(dir.path()).execute_batch("CREATE TRIGGER reject_operation BEFORE INSERT ON host_operations BEGIN SELECT RAISE(ABORT,'injected ledger failure'); END;").unwrap();
    let delivery = OperationId::new();
    assert!(host
        .inject(delivery, child, "atomic delivery".into())
        .await
        .is_err());
    assert_eq!(app.session(child).await.unwrap().session.revision, before);
    assert_eq!(
        db(dir.path())
            .query_row(
                "SELECT count(*) FROM messages WHERE session_id=?1",
                [child.to_string()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        count
    );
    db(dir.path())
        .execute_batch("DROP TRIGGER reject_operation")
        .unwrap();
    let receipt = host
        .inject(delivery, child, "atomic delivery".into())
        .await
        .unwrap();
    assert_eq!(
        app.message(receipt.message_id)
            .await
            .unwrap()
            .input_content()
            .text(),
        "atomic delivery"
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn dropped_operation_reply_keeps_committed_identity_without_starting_it_again() {
    let (_dir, app, gate, owner, source) = fixture().await;
    let id = OperationId::new();
    let operation = crate::operations::HostOperation {
        id,
        source: ash_core::MessageRef {
            session_id: owner,
            message_id: source,
            part_id: None,
        },
        action: crate::operations::HostAction::Create(create("lost reply")),
    };
    let result: Result<crate::operations::OperationReceipt, _> = app
        .call(false, 100, |_unused| {
            let (reply, receiver) = tokio::sync::oneshot::channel();
            drop(receiver);
            crate::runtime::Command::Collaboration(crate::operations::HostCommand::Mutate(
                operation, reply,
            ))
        })
        .await;
    assert!(result.is_err());
    let host = app.collaboration(owner, source).await.unwrap();
    let receipt = host.create(id, create("lost reply")).await.unwrap();
    app.drain(owner).await.unwrap();
    let calls = gate.calls.load(Ordering::SeqCst);
    assert_eq!(
        host.create(id, create("lost reply")).await.unwrap(),
        receipt
    );
    app.drain(owner).await.unwrap();
    assert_eq!(gate.calls.load(Ordering::SeqCst), calls);
    assert_eq!(app.sessions(None, Some(owner)).await.unwrap().len(), 2);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_host_tasks_require_an_accepted_original_request_and_preserve_its_route() {
    let (dir, app, gate, _, _) = fixture().await;
    let project = app.projects().await.unwrap()[0].id;
    let bot = SessionId::new();
    app.create_bot(crate::CreateBot {
        id: bot,
        project_id: project,
        config: crate::BotConfiguration {
            name: "host bot".into(),
            profile: ash_agent::Profile::builtin("bot").unwrap(),
            model: None,
            enabled: true,
        },
    })
    .await
    .unwrap();
    app.save_channel(crate::ChannelConfiguration {
        id: "host-local".into(),
        name: "local".into(),
        bot_id: bot,
        transport: crate::ChannelTransport::Local,
        conversation: "chat".into(),
        allowed_senders: vec!["trusted".into()],
        enabled: true,
    })
    .await
    .unwrap();
    let incoming = |id: &str| crate::ChannelInput {
        external_id: id.into(),
        conversation: "chat".into(),
        sender: "trusted".into(),
        reply_context: None,
        input: "request".into(),
    };
    let source = app
        .receive_channel("host-local".into(), incoming("accepted"))
        .await
        .unwrap()
        .message_id;
    app.drain(bot).await.unwrap();
    gate.started.notified().await;
    let host = app.collaboration(bot, source).await.unwrap();
    assert!(host
        .create(OperationId::new(), create("missing request"))
        .await
        .is_err());
    let mut request = create("routed task");
    request.request_id = Some(source);
    let child = host.create(OperationId::new(), request).await.unwrap();
    app.drain(bot).await.unwrap();
    let associated = db(dir.path())
        .query_row(
            "SELECT channel_input_id FROM bot_tasks WHERE task_input_id=?1",
            [child.message_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .unwrap();
    assert_eq!(associated, source.to_string());
    let followup = host
        .followup(
            OperationId::new(),
            child.agent_id,
            AgentTask {
                input: "next routed task".into(),
                request_id: Some(source),
            },
        )
        .await
        .unwrap();
    app.drain(bot).await.unwrap();
    assert_eq!(
        db(dir.path())
            .query_row(
                "SELECT channel_input_id FROM bot_tasks WHERE task_input_id=?1",
                [followup.message_id.to_string()],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        source.to_string()
    );
    gate.hold.store(true, Ordering::SeqCst);
    app.receive_channel("host-local".into(), incoming("holding"))
        .await
        .unwrap();
    // Wait for a real active execution before accepting another followup-only channel input.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while app.session(bot).await.unwrap().active_message_id.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let queued = app
        .receive_channel("host-local".into(), incoming("not-claimed"))
        .await
        .unwrap()
        .message_id;
    let mut invalid = create("unaccepted route");
    invalid.request_id = Some(queued);
    assert!(host.create(OperationId::new(), invalid).await.is_err());
    app.stop(bot).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn program_creation_preserves_the_existing_root_tree_limit() {
    let (dir, app, _, owner, source) = fixture().await;
    let host = app.collaboration(owner, source).await.unwrap();
    assert!(host.create(OperationId::new(), create(" ")).await.is_err());
    let mut c = db(dir.path());
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    let tx = c.transaction().unwrap();
    for _ in 0..199 {
        let child = SessionId::new();
        let branch = ash_core::BranchId::new();
        tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,config,created_at,updated_at) SELECT ?1,project_id,id,id,?2,'fixture',config,created_at,updated_at FROM sessions WHERE id=?3", rusqlite::params![child.to_string(),branch.to_string(),owner.to_string()]).unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id,request) VALUES(?1,?2,'{}')",
            rusqlite::params![branch.to_string(), child.to_string()],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    assert!(matches!(
        host.create(OperationId::new(), create("one too many"))
            .await,
        Err(AshError::App(AppError::Overloaded))
    ));
    assert_eq!(app.sessions(None, Some(owner)).await.unwrap().len(), 200);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_schema_twenty_three_migration_reopens_in_the_real_host() {
    let (dir, app, gate, owner, source) = fixture().await;
    app.shutdown().await.unwrap();
    let old_schema = include_str!("../../../../scripts/fixtures/messages-schema22.sql");
    let old_creation = &old_schema[old_schema.find("CREATE TABLE agent_creations (").unwrap()..];
    let c = db(dir.path());
    c.execute_batch("DROP TABLE host_operations; DROP TABLE agent_creations;")
        .unwrap();
    c.execute_batch(old_creation).unwrap();
    c.execute_batch("PRAGMA user_version=22").unwrap();
    drop(c);
    assert!(App::open(config(dir.path()), models(gate.clone()))
        .await
        .is_err());
    let path = dir.path().to_path_buf();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("python3")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/migrate-schema23.py"))
            .arg("--data-dir")
            .arg(path)
            .arg("--apply")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let app = App::open(config(dir.path()), models(gate)).await.unwrap();
    assert_eq!(
        app.message(source).await.unwrap().input_content().text(),
        "original request"
    );
    let host = app.collaboration(owner, source).await.unwrap();
    let operation = OperationId::new();
    let receipt = host
        .create(operation, create("post-migration child"))
        .await
        .unwrap();
    app.drain(owner).await.unwrap();
    assert_eq!(
        host.create(operation, create("post-migration child"))
            .await
            .unwrap(),
        receipt
    );
    app.shutdown().await.unwrap();
}
