use super::*;
use crate::{
    session_publication::{BranchScope, CloseReason, Delivery},
    App, BotConfiguration, BotProfile, CreateBot,
};
use ash_core::{
    Input, InputMode, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProjectId,
    ProtocolError, StopReason,
};
use std::sync::Arc;
use std::time::Duration;

struct Answer;
impl ModelClient for Answer {
    fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("confirmed output".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn request(enabled: bool, project: ProjectId) -> CreateBot {
    CreateBot {
        id: SessionId::new(),
        config: BotConfiguration {
            name: "owned bot".into(),
            model: None,
            profile: BotProfile::builtin().unwrap(),
            allowed_projects: vec![project],
            enabled,
        },
    }
}

async fn delete(app: &App, id: SessionId, revision: u64) -> Result<()> {
    app.store.delete_bot(id, revision).await
}

#[tokio::test]
async fn bot_delete_requires_stop_and_retires_exact_history_while_preserving_workspace() {
    let (app, project) = App::session_fixture(Arc::new(Answer)).await.unwrap();
    let request = request(true, project);
    let id = request.id;
    let bot = app.create_bot(request.clone()).await.unwrap();
    let workspace = bot.workspace.id;
    let scope = BranchScope {
        session_id: id,
        branch_id: bot.session.session.selected_branch_id,
    };
    assert!(matches!(
        delete(&app, id, 0).await,
        Err(AshError::App(AppError::Busy))
    ));
    assert!(app.bot(id).await.unwrap().configuration.enabled);
    let processed = ItemId::new();
    app.send(
        scope.branch_id,
        processed,
        Input::user("produce history"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), app.drain(id))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), app.stop(id))
        .await
        .unwrap()
        .unwrap();
    let pending = ItemId::new();
    app.send(
        scope.branch_id,
        pending,
        Input::user("remains queued"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    let revision = app.bot(id).await.unwrap().session.session.revision;
    assert!(matches!(
        delete(&app, id, revision - 1).await,
        Err(AshError::App(AppError::Conflict))
    ));
    let mut watch = app
        .watch_session(scope)
        .await
        .unwrap()
        .start_after_snapshot();
    let schedule = Uuid::new_v4();
    app.store.call(move |c| {
        c.execute("INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES(?1,?2,'{}',0,1)", params![schedule.to_string(), id.to_string()]).map_err(db)?;
        c.execute("INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,started_at,result) VALUES(?1,1,1,'{}')", [schedule.to_string()]).map_err(db)?;
        Ok(())
    }).await.unwrap();
    assert!(matches!(
        delete(&app, id, revision).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.store
        .call(move |c| {
            c.execute(
                "UPDATE bot_schedule_runs SET finished_at=2 WHERE schedule_id=?1",
                [schedule.to_string()],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    app.store
        .schedule_tokens
        .lock()
        .insert(schedule, ash_core::CancellationToken::new());
    assert!(matches!(
        delete(&app, id, revision).await,
        Err(AshError::App(AppError::Busy))
    ));
    app.store.schedule_tokens.lock().remove(&schedule);
    delete(&app, id, revision).await.unwrap();
    assert!(matches!(
        watch.recv().await,
        Some(Delivery::Closed {
            reason: CloseReason::NotFound,
            ..
        })
    ));
    assert!(matches!(
        app.bot(id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(matches!(
        delete(&app, id, revision).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(app.create_bot(request).await.is_err());
    assert!(app.create_session(id, project, None).await.is_err());
    let catalog = app.open_catalog().await.unwrap();
    assert!(catalog
        .snapshot()
        .projects
        .iter()
        .all(|row| row.id != workspace));
    app.store.call(move |c| {
        let kept: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM bot_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.project_id=?1 AND w.bot_id IS NULL)", [workspace.to_string()], |r| r.get(0)).map_err(db)?;
        assert!(kept);
        let clean: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id=?1)
            AND NOT EXISTS(SELECT 1 FROM branches WHERE session_id=?1)
            AND NOT EXISTS(SELECT 1 FROM items WHERE session_id=?1)
            AND NOT EXISTS(SELECT 1 FROM queue WHERE session_id=?1)
            AND NOT EXISTS(SELECT 1 FROM bot_allowed_projects WHERE bot_id=?1)
            AND NOT EXISTS(SELECT 1 FROM bot_schedules WHERE bot_id=?1)
            AND NOT EXISTS(SELECT 1 FROM bot_schedule_runs WHERE schedule_id=?2)", params![id.to_string(), schedule.to_string()], |r| r.get(0)).map_err(db)?;
        assert!(clean);
        assert!(!c.prepare("PRAGMA foreign_key_check").map_err(db)?.exists([]).map_err(db)?);
        Ok(())
    }).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_delete_rolls_back_if_an_external_reference_cannot_be_preserved() {
    let (app, project) = App::session_fixture(Arc::new(Answer)).await.unwrap();
    let req = request(false, project);
    let id = req.id;
    let bot = app.create_bot(req).await.unwrap();
    let scope = BranchScope {
        session_id: id,
        branch_id: bot.session.session.selected_branch_id,
    };
    let mut watch = app
        .watch_session(scope)
        .await
        .unwrap()
        .start_after_snapshot();
    app.store.call(move |c| {
        c.execute_batch("CREATE TABLE retained_reference(session TEXT NOT NULL REFERENCES sessions(id)) STRICT").map_err(db)?;
        c.execute("INSERT INTO retained_reference VALUES (?1)", [id.to_string()]).map_err(db)?;
        Ok(())
    }).await.unwrap();
    assert!(delete(&app, id, 0).await.is_err());
    assert!(!app.bot(id).await.unwrap().configuration.enabled);
    assert_eq!(
        app.bot(id).await.unwrap().configuration.allowed_projects,
        [project]
    );
    app.store
        .call(move |c| {
            let no_tombstone: bool = c
                .query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM session_tombstones WHERE session_id=?1)",
                    [id.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)?;
            assert!(no_tombstone);
            c.execute_batch("DROP TABLE retained_reference")
                .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    delete(&app, id, 0).await.unwrap();
    assert!(matches!(
        watch.recv().await,
        Some(Delivery::Closed {
            reason: CloseReason::NotFound,
            ..
        })
    ));
    app.shutdown().await.unwrap();
}

struct TreeModel(tokio::sync::Semaphore);

impl ModelClient for TreeModel {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        if request.context.current().unwrap().0.text() == "active parent" {
            self.0.add_permits(1);
            return Ok(Box::pin(futures::stream::pending()));
        }
        Answer.stream(request)
    }
}

#[tokio::test]
async fn bot_delete_managed_tree_closes_all_watches_only_after_commit() {
    use crate::storage::collaboration::{ChildRequest, ChildSource};

    let model = Arc::new(TreeModel(tokio::sync::Semaphore::new(0)));
    let (app, project) = App::session_fixture(model.clone()).await.unwrap();
    let created = app.create_bot(request(true, project)).await.unwrap();
    let root = session_access::scope(&created.session.session);
    let source_item = ItemId::new();
    app.send(
        root.branch_id,
        source_item,
        Input::user("active parent"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), model.0.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let child = app
        .create_child(ChildRequest {
            source: ChildSource {
                scope: root,
                item: source_item,
            },
            child: SessionId::new(),
            input_item: ItemId::new(),
            name: "child".into(),
            input: Input::user("finish child"),
            workspace: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        app.delete_bot(root.session_id, created.session.session.revision)
            .await,
        Err(AshError::App(AppError::Busy))
    ));
    tokio::time::timeout(Duration::from_secs(3), app.stop(root.session_id))
        .await
        .unwrap()
        .unwrap();
    let revision = app
        .bot(root.session_id)
        .await
        .unwrap()
        .session
        .session
        .revision;
    let mut watches = Vec::new();
    for scope in [root, child.scope] {
        watches.push(
            app.watch_session(scope)
                .await
                .unwrap()
                .start_after_snapshot(),
        );
    }
    let retained = child.input_item;
    app.store
        .call(move |c| {
            c.execute_batch(
                "CREATE TABLE retained_child_item(item TEXT NOT NULL REFERENCES items(id)) STRICT",
            )
            .map_err(db)?;
            c.execute(
                "INSERT INTO retained_child_item VALUES (?1)",
                [retained.to_string()],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(app.delete_bot(root.session_id, revision).await.is_err());
    for scope in [root, child.scope] {
        assert!(
            app.watch_session(scope).await.is_ok(),
            "rollback retired {scope:?}"
        );
    }
    let workspace = created.workspace.id;
    app.store
        .call(move |c| {
            c.execute_batch("DROP TABLE retained_child_item")
                .map_err(db)?;
            Ok(())
        })
        .await
        .unwrap();
    app.delete_bot(root.session_id, revision).await.unwrap();
    for mut watch in watches {
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), watch.recv())
                .await
                .unwrap(),
            Some(Delivery::Closed {
                reason: CloseReason::NotFound,
                ..
            })
        ));
    }
    for scope in [root, child.scope] {
        assert!(matches!(
            app.watch_session(scope).await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(app
            .create_session(scope.session_id, project, None)
            .await
            .is_err());
    }
    app.store.call(move |c| {
        let preserved: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM bot_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.project_id=?1 AND w.bot_id IS NULL)", [workspace.to_string()], |r| r.get(0)).map_err(db)?;
        assert!(preserved);
        assert!(!c.prepare("PRAGMA foreign_key_check").map_err(db)?.exists([]).map_err(db)?);
        Ok(())
    }).await.unwrap();
    app.shutdown().await.unwrap();
}
