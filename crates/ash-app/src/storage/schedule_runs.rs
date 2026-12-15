//! Bot schedule management and durable run history.

use super::{schedules, Result, Store};
use crate::{BotSchedule, ScheduleRun, ScheduleRunPage};
use ash_core::{AppError, SessionId};
use uuid::Uuid;

impl Store {
    pub(crate) async fn bot_schedules(&self, bot: SessionId) -> Result<Vec<BotSchedule>> {
        self.writer_call(move |c, owners| {
            owners.sessions()?;
            schedules::list_in(c, bot)
        })
        .await
    }

    pub(crate) async fn bot_schedule_runs(
        &self,
        bot: SessionId,
        id: Uuid,
        before: Option<i64>,
    ) -> Result<ScheduleRunPage> {
        self.writer_call(move |c, owners| {
            owners.sessions()?;
            schedules::runs_in(c, bot, id, before)
        })
        .await
    }

    pub(crate) async fn bot_schedule_run(
        &self,
        bot: SessionId,
        id: Uuid,
        scheduled_at: i64,
    ) -> Result<ScheduleRun> {
        self.writer_call(move |c, owners| {
            owners.sessions()?;
            schedules::run_in(c, bot, id, scheduled_at)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ScheduleAction, ScheduleConfig, ScheduleNotification, ScheduleRunStatus};
    use ash_core::{AshError, ModelClient, ModelRequest, ModelStream, ProtocolError};
    use std::sync::Arc;

    struct Never;
    impl ModelClient for Never {
        fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            panic!("schedule management does not execute a model")
        }
    }

    async fn fixture() -> (crate::App, SessionId) {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let bot = SessionId::new();
        app.create_session(bot, project, None).await.unwrap();
        app.store
            .call(move |c| {
                c.execute(
                    "INSERT INTO bots(session_id,enabled,creation_spec) VALUES (?1,1,'{}')",
                    [bot.to_string()],
                )
                .map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        (app, bot)
    }

    fn prompt() -> ScheduleConfig {
        ScheduleConfig {
            name: " reminder ".into(),
            enabled: true,
            interval_seconds: 60,
            action: ScheduleAction::Prompt {
                prompt: "hello".into(),
            },
        }
    }

    #[tokio::test]
    async fn candidate_management_uses_shared_validation_revision_and_bot_scope() {
        let (app, bot) = fixture().await;
        let schedule = app.create_bot_schedule(bot, prompt()).await.unwrap();
        assert_eq!(schedule.config.name, "reminder");
        assert_eq!(app.bot_schedules(bot).await.unwrap().len(), 1);
        assert!(matches!(
            app.bot_schedule_runs(SessionId::new(), schedule.id, None)
                .await,
            Err(AshError::App(AppError::NotFound))
        ));
        assert!(matches!(
            app.update_bot_schedule_with_confirmation(bot, schedule.id, prompt(), 99, true)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        let mut script = prompt();
        script.action = ScheduleAction::Script {
            script: "echo hi".into(),
            notify: ScheduleNotification::None,
            timeout_seconds: Some(10),
        };
        assert!(matches!(
            app.update_bot_schedule_with_confirmation(
                bot,
                schedule.id,
                script.clone(),
                schedule.revision,
                false
            )
            .await,
            Err(AshError::App(AppError::Forbidden))
        ));
        let saved = app
            .update_bot_schedule_with_confirmation(
                bot,
                schedule.id,
                script.clone(),
                schedule.revision,
                true,
            )
            .await
            .unwrap();
        script.enabled = false;
        let disabled = app
            .update_bot_schedule_with_confirmation(bot, schedule.id, script, saved.revision, false)
            .await
            .unwrap();
        assert!(!disabled.config.enabled);
        app.delete_bot_schedule(bot, schedule.id, disabled.revision)
            .await
            .unwrap();
        assert!(app.bot_schedules(bot).await.unwrap().is_empty());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn schedule_management_publishes_only_confirmed_changes() {
        use crate::session_publication::{CatalogEvent, Delivery};
        use std::time::Duration;
        let (app, bot) = fixture().await;
        let mut catalog = app.open_catalog().await.unwrap().start_after_snapshot();
        let schedule = app.create_bot_schedule(bot, prompt()).await.unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("missing schedule change");
        };
        assert_eq!(
            &*batch.events,
            &[CatalogEvent::SchedulesUpdated { bot_id: bot }]
        );
        assert!(app
            .update_bot_schedule(bot, schedule.id, prompt(), 99)
            .await
            .is_err());
        assert!(
            tokio::time::timeout(Duration::from_millis(30), catalog.recv())
                .await
                .is_err()
        );
        app.delete_bot_schedule(bot, schedule.id, schedule.revision)
            .await
            .unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("missing schedule removal");
        };
        assert_eq!(
            &*batch.events,
            &[CatalogEvent::SchedulesUpdated { bot_id: bot }]
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn interrupted_occurrence_remains_queryable_at_original_time_without_replay() {
        let (app, bot) = fixture().await;
        let schedule = app.create_bot_schedule(bot, prompt()).await.unwrap();
        let id = schedule.id;
        app.store.call(move |c| {
            let run = crate::ScheduleRun::new(12345, ScheduleRunStatus::Running);
            c.execute("INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,started_at,result,stdout,stderr) VALUES(?1,?2,?3,?4,'partial','')", rusqlite::params![id.to_string(), run.summary.scheduled_at, 12346, super::super::encode(&run.summary.data)?]).map_err(super::super::db)?;
            let tx = c.transaction().map_err(super::super::db)?;
            super::super::schedules::recover_in(&tx)?;
            tx.commit().map_err(super::super::db)?;
            Ok(())
        }).await.unwrap();
        let page = app.bot_schedule_runs(bot, id, None).await.unwrap();
        assert_eq!(page.runs.len(), 1);
        assert_eq!(page.runs[0].scheduled_at, 12345);
        assert_eq!(page.runs[0].data.status, ScheduleRunStatus::Interrupted);
        assert_eq!(
            page.runs[0].data.notification,
            crate::ScheduleNotificationResult::Suppressed
        );
        let run = app.bot_schedule_run(bot, id, 12345).await.unwrap();
        assert_eq!(run.stdout, "partial");
        assert_eq!(app.bot_schedules(bot).await.unwrap()[0].running_at, None);
        app.store
            .call(move |c| {
                let queued: i64 = c
                    .query_row(
                        "SELECT count(*) FROM queue WHERE session_id=?1",
                        [bot.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(super::super::db)?;
                assert_eq!(queued, 0, "recovery must not replay the occurrence");
                Ok(())
            })
            .await
            .unwrap();
        app.shutdown().await.unwrap();
    }
}

impl Store {
    /// Revalidate a due scan hint and commit the prompt occurrence with its queue input.
    pub(crate) async fn queue_scheduled_prompt(
        &self,
        value: BotSchedule,
        now: i64,
        route: std::sync::Arc<str>,
    ) -> Result<Option<crate::ScheduleRunSummary>> {
        use crate::session::ScheduledInputResult;
        use crate::session_publication::BranchScope;
        use ash_core::{AshError, InputMode};
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let catalog = owners.catalog()?;
            catalog.lock().check_valid()?;
            let owners = owners.sessions()?;
            let session = match super::get_session(c, value.bot_id) {
                Ok(session) => session,
                Err(AshError::App(AppError::NotFound)) => return Ok(None),
                Err(error) => return Err(error),
            };
            let owner = owners
                .get_mut(&value.bot_id)
                .ok_or(AppError::StorageUnavailable)?;
            let tx = c.transaction().map_err(super::db)?;
            let staged = (|| {
                let crate::ScheduleAction::Prompt { prompt } = &value.config.action else {
                    return Err(AppError::Conflict.into());
                };
                if flags.is_stopping(&session)
                    || !super::session_access::allows_web_bot(&tx, &session, &route, true)?
                {
                    return Ok(None);
                }
                let Some((due, branch)) = schedules::advance(&tx, &flags, &value, now)? else {
                    return Ok(None);
                };
                let item = Uuid::new_v5(&value.id, &due.to_be_bytes()).into();
                let scope = BranchScope {
                    session_id: value.bot_id,
                    branch_id: branch,
                };
                let staged = owner.stage_scheduled_input(
                    &tx,
                    scope,
                    item,
                    value.id,
                    due,
                    prompt,
                    InputMode::Followup,
                )?;
                let mut run =
                    crate::ScheduleRun::new(due, crate::ScheduleRunStatus::Succeeded).summary;
                match staged.result {
                    ScheduledInputResult::Queued(item) => {
                        run.data.notification = crate::ScheduleNotificationResult::Queued;
                        run.data.delivered = Some(item);
                        run.data.branch_id = Some(branch);
                    }
                    ScheduledInputResult::Replay(_) => {
                        run.data.notification = crate::ScheduleNotificationResult::Queued
                    }
                    ScheduledInputResult::Coalesced => {
                        run.data.notification = crate::ScheduleNotificationResult::Coalesced
                    }
                }
                schedules::insert_run(&tx, value.id, &run)?;
                schedules::prune(&tx, value.id)?;
                Ok(Some((run, staged)))
            })();
            match super::startup::commit_staged(tx, staged) {
                Ok(Some((run, staged))) => {
                    if let Some(plan) = staged.publication {
                        owner.publication.publish(plan);
                    }
                    if staged.wake {
                        wake.ready.notify_one();
                    }
                    catalog.lock().schedules_updated(value.bot_id);
                    Ok(Some(run))
                }
                Ok(None) => Ok(None),
                Err(error) => {
                    if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                        owner.publication.invalidate();
                        catalog.lock().invalidate();
                    }
                    Err(error)
                }
            }
        })
        .await
    }
}

#[cfg(test)]
mod due_tests {
    use super::*;
    use crate::{
        session_publication::{BranchScope, Delivery, Event},
        ScheduleAction, ScheduleConfig, ScheduleNotificationResult,
    };
    use ash_core::{AshError, ModelId, ProjectId};
    use rusqlite::{params, Connection};
    use std::sync::Arc;

    async fn fixture() -> (
        Store,
        std::thread::JoinHandle<Connection>,
        BranchScope,
        BotSchedule,
    ) {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        ash_migrate::initialize_flat_preview(&c).unwrap();
        let project = ProjectId::new();
        let bot = SessionId::new();
        let config = ash_agent::AgentConfig::new(
            ModelId::new("fixture/text"),
            Some(ash_agent::Profile::builtin("bot").unwrap()),
            None,
        );
        let session = super::super::configured_root(bot, project, config);
        let scope = BranchScope {
            session_id: bot,
            branch_id: session.selected_branch_id,
        };
        let tx = c.transaction().unwrap();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,'/bot-workspace')",
            [project.to_string()],
        )
        .unwrap();
        super::super::session_access::insert_root(&tx, &session).unwrap();
        tx.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,'{}')",
            [bot.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
            params![project.to_string(), bot.to_string()],
        )
        .unwrap();
        tx.commit().unwrap();
        let (store, worker) = Store::in_memory_fixture(c);
        store
            .initialize_host(Arc::from("fixture/text"))
            .await
            .unwrap();
        let schedule = store
            .create_bot_schedule(
                bot,
                ScheduleConfig {
                    name: "fixture".into(),
                    enabled: true,
                    interval_seconds: 60,
                    action: ScheduleAction::Prompt {
                        prompt: "run".into(),
                    },
                },
                None,
            )
            .await
            .unwrap();
        let id = schedule.id;
        store
            .call(move |c| {
                c.execute(
                    "UPDATE bot_schedules SET next_at=1000 WHERE id=?1",
                    [id.to_string()],
                )
                .map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        let schedule = store.bot_schedules(bot).await.unwrap().pop().unwrap();
        (store, worker, scope, schedule)
    }

    #[tokio::test]
    async fn due_prompt_commits_queue_and_ledger_once_and_coalesces_pending_occurrences() {
        let (store, worker, scope, schedule) = fixture().await;
        let mut watch = store
            .open_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        let run = store
            .queue_scheduled_prompt(schedule.clone(), 61000, Arc::from("fixture/text"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.scheduled_at, 61000);
        let expected = Uuid::new_v5(&schedule.id, &61000_i64.to_be_bytes()).into();
        assert_eq!(run.data.delivered, Some(expected));
        assert_eq!(run.data.notification, ScheduleNotificationResult::Queued);
        let Some(Delivery::Batch(batch)) = watch.recv().await else {
            panic!("session watch closed")
        };
        assert!(batch
            .events
            .iter()
            .any(|e| matches!(e, Event::QueueUpdated(_))));
        assert!(store
            .queue_scheduled_prompt(schedule.clone(), 61000, Arc::from("fixture/text"))
            .await
            .unwrap()
            .is_none());
        let next = store
            .bot_schedules(scope.session_id)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(next.next_at, 121000);
        let coalesced = store
            .queue_scheduled_prompt(next, 121000, Arc::from("fixture/text"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            coalesced.data.notification,
            ScheduleNotificationResult::Coalesced
        );
        let page = store
            .bot_schedule_runs(scope.session_id, schedule.id, None)
            .await
            .unwrap();
        assert_eq!(
            page.runs.iter().map(|r| r.scheduled_at).collect::<Vec<_>>(),
            [121000, 61000]
        );
        store
            .call(move |c| {
                let count: i64 = c
                    .query_row(
                        "SELECT count(*) FROM queue WHERE session_id=?1",
                        [scope.session_id.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(super::super::db)?;
                assert_eq!(count, 1);
                Ok(())
            })
            .await
            .unwrap();
        store.close().await.unwrap();
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn failed_commit_invalidates_owner_and_never_publishes_a_staged_input() {
        use crate::session_publication::CloseReason;
        let (store, worker, scope, schedule) = fixture().await;
        let mut watch = store
            .open_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        store
            .call(|c| {
                c.commit_hook(Some(|| true)).map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            store
                .queue_scheduled_prompt(schedule.clone(), 61000, Arc::from("fixture/text"))
                .await,
            Err(AshError::App(AppError::OutcomeUnknown))
        ));
        assert!(matches!(
            watch.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
        store
            .call(move |c| {
                c.commit_hook(None::<fn() -> bool>)
                    .map_err(super::super::db)?;
                let count: i64 = c
                    .query_row(
                        "SELECT count(*) FROM bot_schedule_runs WHERE schedule_id=?1",
                        [schedule.id.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(super::super::db)?;
                assert_eq!(count, 0);
                Ok(())
            })
            .await
            .unwrap();
        store.close().await.unwrap();
        worker.join().unwrap();
    }

    async fn script(store: &Store, scope: BranchScope, schedule: BotSchedule) -> BotSchedule {
        let config = ScheduleConfig {
            name: "fixture".into(),
            enabled: true,
            interval_seconds: 60,
            action: ScheduleAction::Script {
                script: "fixture, never executed".into(),
                notify: crate::ScheduleNotification::Inject,
                timeout_seconds: Some(1),
            },
        };
        store
            .update_bot_schedule(
                scope.session_id,
                schedule.id,
                config,
                schedule.revision,
                true,
                None,
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn script_claim_settles_durable_occurrence_and_injects_only_after_commit() {
        let (store, worker, scope, schedule) = fixture().await;
        let schedule = script(&store, scope, schedule).await;
        assert!(store
            .due_bot_schedules(61000, None, false)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .due_bot_schedules(61000, None, true)
                .await
                .unwrap()
                .len(),
            1
        );
        let mut watch = store
            .open_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        let (due, workspace, cancel) = store
            .claim_scheduled_script(schedule.clone(), 61000, Arc::from("fixture/text"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(due, 61000);
        assert_eq!(workspace, std::path::PathBuf::from("/bot-workspace"));
        assert!(!cancel.is_cancelled());
        assert!(store
            .due_bot_schedules(121000, None, true)
            .await
            .unwrap()
            .is_empty());
        let mut run = crate::ScheduleRun::new(due, crate::ScheduleRunStatus::Succeeded);
        run.stdout = "fixture output".into();
        store
            .finish_scheduled_script(schedule.clone(), run, true, Arc::from("fixture/text"))
            .await
            .unwrap();
        let Some(Delivery::Batch(batch)) = watch.recv().await else {
            panic!("session closed")
        };
        assert!(batch
            .events
            .iter()
            .any(|e| matches!(e, Event::QueueUpdated(_))));
        let saved = store
            .bot_schedule_run(scope.session_id, schedule.id, due)
            .await
            .unwrap();
        assert_eq!(saved.stdout, "fixture output");
        assert_eq!(
            saved.summary.data.notification,
            ScheduleNotificationResult::Queued
        );
        assert_eq!(
            saved.summary.data.delivered,
            Some(Uuid::new_v5(&schedule.id, &due.to_be_bytes()).into())
        );
        store
            .call(move |c| {
                let dispatch: String = c
                    .query_row(
                        "SELECT dispatch_state FROM sessions WHERE id=?1",
                        [scope.session_id.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(super::super::db)?;
                assert_eq!(
                    dispatch, "idle",
                    "injected notifications must remain passive"
                );
                Ok(())
            })
            .await
            .unwrap();
        store.close().await.unwrap();
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn changed_schedule_cancels_claim_and_suppresses_late_output() {
        let (store, worker, scope, schedule) = fixture().await;
        let schedule = script(&store, scope, schedule).await;
        let (due, _, token) = store
            .claim_scheduled_script(schedule.clone(), 61000, Arc::from("fixture/text"))
            .await
            .unwrap()
            .unwrap();
        let mut config = schedule.config.clone();
        config.enabled = false;
        store
            .update_bot_schedule(
                scope.session_id,
                schedule.id,
                config,
                schedule.revision,
                false,
                None,
            )
            .await
            .unwrap();
        assert!(token.is_cancelled());
        let mut run = crate::ScheduleRun::new(due, crate::ScheduleRunStatus::Succeeded);
        run.stdout = "late output".into();
        store
            .finish_scheduled_script(schedule.clone(), run, true, Arc::from("fixture/text"))
            .await
            .unwrap();
        let result = store
            .bot_schedule_run(scope.session_id, schedule.id, due)
            .await
            .unwrap();
        assert_eq!(
            result.summary.data.notification,
            ScheduleNotificationResult::Suppressed
        );
        assert_eq!(result.summary.data.delivered, None);
        store
            .call(move |c| {
                let count: i64 = c
                    .query_row(
                        "SELECT count(*) FROM queue WHERE session_id=?1",
                        [scope.session_id.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(super::super::db)?;
                assert_eq!(count, 0);
                Ok(())
            })
            .await
            .unwrap();
        store.close().await.unwrap();
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn failed_script_claim_does_not_install_a_cancellation_token() {
        use crate::session_publication::CloseReason;
        let (store, worker, scope, schedule) = fixture().await;
        let schedule = script(&store, scope, schedule).await;
        let mut watch = store
            .open_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        store
            .call(|c| {
                c.commit_hook(Some(|| true)).map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            store
                .claim_scheduled_script(schedule.clone(), 61000, Arc::from("fixture/text"))
                .await,
            Err(AshError::App(AppError::OutcomeUnknown))
        ));
        assert!(!store.schedule_tokens.lock().contains_key(&schedule.id));
        assert!(matches!(
            watch.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
        store
            .call(move |c| {
                c.commit_hook(None::<fn() -> bool>)
                    .map_err(super::super::db)?;
                let count: i64 = c
                    .query_row(
                        "SELECT count(*) FROM bot_schedule_runs WHERE schedule_id=?1",
                        [schedule.id.to_string()],
                        |r| r.get(0),
                    )
                    .map_err(super::super::db)?;
                assert_eq!(count, 0);
                Ok(())
            })
            .await
            .unwrap();
        store.close().await.unwrap();
        worker.join().unwrap();
    }
}

impl Store {
    pub(crate) async fn due_bot_schedules(
        &self,
        through: i64,
        after: Option<(i64, Uuid)>,
        include_scripts: bool,
    ) -> Result<Vec<BotSchedule>> {
        self.writer_call(move |c, owners| {
            owners.sessions()?;
            schedules::due_in(c, through, after, include_scripts, false)
        })
        .await
    }

    pub(crate) async fn claim_scheduled_script(
        &self,
        value: BotSchedule,
        now: i64,
        route: std::sync::Arc<str>,
    ) -> Result<Option<(i64, std::path::PathBuf, ash_core::CancellationToken)>> {
        use ash_core::AshError;
        let control = self.control.clone();
        let tokens = self.schedule_tokens.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            if !matches!(value.config.action, crate::ScheduleAction::Script { .. }) {
                return Err(AppError::Conflict.into());
            }
            let session = match super::get_session(c, value.bot_id) {
                Ok(session) => session,
                Err(AshError::App(AppError::NotFound)) => return Ok(None),
                Err(error) => return Err(error),
            };
            let catalog = owners.catalog()?;
            catalog.lock().check_valid()?;
            let owners = owners.sessions()?;
            let owner = owners
                .get_mut(&value.bot_id)
                .ok_or(AppError::StorageUnavailable)?;
            owner.publication.check_valid()?;
            let tx = c.transaction().map_err(super::db)?;
            let staged = (|| {
                if flags.is_stopping(&session)
                    || !super::session_access::allows_web_bot(&tx, &session, &route, true)?
                {
                    return Ok(None);
                }
                let Some((due, _)) = schedules::advance(&tx, &flags, &value, now)? else {
                    return Ok(None);
                };
                let workspace = super::get_project(&tx, session.project_id)?.directory;
                let mut run =
                    crate::ScheduleRun::new(due, crate::ScheduleRunStatus::Running).summary;
                run.started_at = Some(crate::schedules::now_ms());
                schedules::insert_run(&tx, value.id, &run)?;
                Ok(Some((due, workspace)))
            })();
            match super::startup::commit_staged(tx, staged) {
                Ok(Some((due, workspace))) => {
                    let token = ash_core::CancellationToken::new();
                    tokens.lock().insert(value.id, token.clone());
                    catalog.lock().schedules_updated(value.bot_id);
                    Ok(Some((due, workspace, token)))
                }
                Ok(None) => Ok(None),
                Err(error) => {
                    if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                        owner.publication.invalidate();
                        catalog.lock().invalidate();
                    }
                    Err(error)
                }
            }
        })
        .await
    }

    pub(crate) async fn finish_scheduled_script(
        &self,
        started: BotSchedule,
        mut run: ScheduleRun,
        allow_notification: bool,
        route: std::sync::Arc<str>,
    ) -> Result<()> {
        use crate::session::ScheduledInputResult;
        use crate::session_publication::BranchScope;
        use ash_core::AshError;
        let control = self.control.clone();
        let wake = self.input_changes.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            let catalog = owners.catalog()?;
            catalog.lock().check_valid()?;
            let owners = owners.sessions()?;
            let tx = c.transaction().map_err(super::db)?;
            let staged = (|| {
                let current = match schedules::schedule(&tx, started.bot_id, started.id) {
                    Ok(value) => value,
                    Err(AshError::App(AppError::NotFound)) => return Ok(None),
                    Err(error) => return Err(error),
                };
                let active: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bot_schedule_runs WHERE schedule_id=?1 AND scheduled_at=?2 AND finished_at IS NULL)", rusqlite::params![started.id.to_string(), run.summary.scheduled_at], |r| r.get(0)).map_err(super::db)?;
                if !active { return Ok(None); }
                owners.get(&current.bot_id).ok_or(AppError::StorageUnavailable)?.publication.check_valid()?;
                if run.summary.finished_at.is_none() || run.summary.data.status == crate::ScheduleRunStatus::Running { return Err(AppError::Conflict.into()); }
                let crate::ScheduleAction::Script { notify, .. } = started.config.action else { return Err(AppError::Conflict.into()); };
                let mut publication = None;
                if let Some(mode) = notify.mode() {
                    run.summary.data.notification = if !allow_notification || !current.config.enabled || current.revision != started.revision { crate::ScheduleNotificationResult::Suppressed } else { crate::ScheduleNotificationResult::NoEligibleOutput };
                    if run.summary.data.notification != crate::ScheduleNotificationResult::Suppressed && run.summary.data.status == crate::ScheduleRunStatus::Succeeded && !run.stdout.trim().is_empty() {
                        let session = super::get_session(&tx, current.bot_id)?;
                        let eligible = !flags.is_stopping(&session) && super::session_access::allows_web_bot(&tx, &session, &route, true)?;
                        let branch = if eligible { schedules::destination(&tx, &flags, current.bot_id)? } else { None };
                        if let Some(branch) = branch {
                            let owner = owners.get(&current.bot_id).ok_or(AppError::StorageUnavailable)?;
                            let item = Uuid::new_v5(&current.id, &run.summary.scheduled_at.to_be_bytes()).into();
                            let scope = BranchScope { session_id: current.bot_id, branch_id: branch };
                            let staged = owner.stage_scheduled_input(&tx, scope, item, current.id, run.summary.scheduled_at, &run.stdout, mode)?;
                            match staged.result {
                                ScheduledInputResult::Queued(item) => {
                                    run.summary.data.notification = crate::ScheduleNotificationResult::Queued;
                                    run.summary.data.delivered = Some(item);
                                    run.summary.data.branch_id = Some(branch);
                                }
                                ScheduledInputResult::Replay(_) => run.summary.data.notification = crate::ScheduleNotificationResult::Queued,
                                ScheduledInputResult::Coalesced => run.summary.data.notification = crate::ScheduleNotificationResult::Coalesced,
                            }
                            publication = Some(staged);
                        } else { run.summary.data.notification = crate::ScheduleNotificationResult::Suppressed; }
                    }
                }
                tx.execute("UPDATE bot_schedule_runs SET finished_at=?3,result=?4,stdout=?5,stderr=?6,started_at=COALESCE(?7,started_at) WHERE schedule_id=?1 AND scheduled_at=?2 AND finished_at IS NULL", rusqlite::params![started.id.to_string(), run.summary.scheduled_at, run.summary.finished_at, super::encode(&run.summary.data)?, run.stdout, run.stderr, run.summary.started_at]).map_err(super::db)?;
                schedules::prune(&tx, started.id)?;
                Ok(Some(publication))
            })();
            match super::startup::commit_staged(tx, staged) {
                Ok(Some(Some(staged))) => {
                    if let Some(plan) = staged.publication {
                        owners.get_mut(&started.bot_id).ok_or(AppError::StorageUnavailable)?.publication.publish(plan);
                    }
                    if staged.wake { wake.ready.notify_one(); }
                    catalog.lock().schedules_updated(started.bot_id);
                    Ok(())
                }
                Ok(Some(None)) => {
                    catalog.lock().schedules_updated(started.bot_id);
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(error) => {
                    if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                        catalog.lock().invalidate();
                        if let Some(owner) = owners.get_mut(&started.bot_id) { owner.publication.invalidate(); }
                    }
                    Err(error)
                }
            }
        }).await
    }
}
