use super::*;
use crate::{
    session::{HistoryCut, HistoryDirection, HistoryItem, HistoryRead},
    session_publication::{BranchScope, MessageSource},
    BotConfiguration, BotProfile, CreateBot,
};
use ash_core::{
    Input, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, StopReason,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

struct TimerModel(Semaphore);

impl ModelClient for TimerModel {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        assert_eq!(
            request.context.current().unwrap().0,
            &Input::user("timer prompt")
        );
        self.0.add_permits(1);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("done".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn timer_dispatches_prompt_to_its_bot_and_does_not_claim_scripts_without_a_runner() {
    let model = Arc::new(TimerModel(Semaphore::new(0)));
    let (app, _) = App::session_fixture(model.clone()).await.unwrap();
    let bot = SessionId::new();
    let created = app
        .create_bot(CreateBot {
            id: bot,
            config: BotConfiguration {
                name: "timer bot".into(),
                model: None,
                profile: BotProfile::builtin().unwrap(),
                allowed_projects: vec![],
                enabled: true,
            },
        })
        .await
        .unwrap();
    let scope = BranchScope {
        session_id: bot,
        branch_id: created.session.session.selected_branch_id,
    };
    let config = |name: &str, action| ScheduleConfig {
        name: name.into(),
        enabled: true,
        interval_seconds: 3600,
        action,
    };
    let prompt = app
        .create_bot_schedule(
            bot,
            config(
                "prompt",
                ScheduleAction::Prompt {
                    prompt: "timer prompt".into(),
                },
            ),
        )
        .await
        .unwrap();
    let script = app
        .create_bot_schedule(
            bot,
            config(
                "script",
                ScheduleAction::Script {
                    script: ":".into(),
                    notify: ScheduleNotification::None,
                    timeout_seconds: Some(1),
                },
            ),
        )
        .await
        .unwrap();
    let due = now_ms() - 500;
    app.store
        .call(move |c| {
            c.execute(
                "UPDATE bot_schedules SET next_at=?1 WHERE bot_id=?2",
                rusqlite::params![due, bot.to_string()],
            )
            .map_err(crate::storage::db)?;
            Ok(())
        })
        .await
        .unwrap();
    app.store.input_changes.schedules.notify_one();

    tokio::time::timeout(Duration::from_secs(5), model.0.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    tokio::time::timeout(Duration::from_secs(5), app.drain(bot))
        .await
        .unwrap()
        .unwrap();

    let id = ItemId::from(Uuid::new_v5(&prompt.id, &due.to_be_bytes()));
    let runs = app
        .bot_schedule_runs(bot, prompt.id, None)
        .await
        .unwrap()
        .runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].scheduled_at, due);
    assert_eq!(runs[0].data.status, ScheduleRunStatus::Succeeded);
    assert_eq!(
        runs[0].data.notification,
        ScheduleNotificationResult::Queued
    );
    assert_eq!(runs[0].data.delivered, Some(id));
    assert_eq!(runs[0].data.branch_id, Some(scope.branch_id));
    assert!(app
        .bot_schedule_runs(bot, script.id, None)
        .await
        .unwrap()
        .runs
        .is_empty());

    let page = app
        .history(
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 8,
            },
        )
        .await
        .unwrap();
    assert!(
        matches!(page.items.as_slice(), [HistoryItem::Message(input), HistoryItem::Message(_)]
        if input.item.id == id && matches!(input.source, MessageSource::ScheduledTask { schedule_id, scheduled_at, .. }
            if schedule_id == prompt.id && scheduled_at == due))
    );
    app.store
        .call(move |c| {
            let accepted: i64 = c.query_row(
            "SELECT count(*) FROM branch_marks WHERE branch_id=?1 AND kind='input_accepted'",
            [scope.branch_id.to_string()], |row| row.get(0),
        ).map_err(crate::storage::db)?;
            assert_eq!(accepted, 1);
            Ok(())
        })
        .await
        .unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn idle_runtime_sleeps_until_the_earliest_enabled_schedule_changes() {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    thread_local! {static QUERIES:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
    async fn reads(app: &App) -> usize {
        // Let the Runtime finish its current scan on the writer before sampling.
        for _ in 0..8 {
            tokio::task::yield_now().await;
            app.store.call(|_| Ok(())).await.unwrap();
        }
        app.store.call(|_| Ok(QUERIES.replace(0))).await.unwrap()
    }
    // Keep Tokio from automatically advancing while SQLite runs on its own thread.
    let clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let (app, _) = App::session_fixture(Arc::new(TimerModel(Semaphore::new(0))))
        .await
        .unwrap();
    app.store
        .call(|c| {
            c.trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(|event| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        if sql.trim_start().starts_with("SELECT") {
                            QUERIES.set(QUERIES.get() + 1);
                        }
                    }
                }),
            );
            Ok(())
        })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    reads(&app).await;
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(reads(&app).await, 0);

    let bot = SessionId::new();
    app.create_bot(CreateBot {
        id: bot,
        config: BotConfiguration {
            name: "clock".into(),
            model: None,
            profile: BotProfile::builtin().unwrap(),
            allowed_projects: vec![],
            enabled: true,
        },
    })
    .await
    .unwrap();
    let config = |seconds| ScheduleConfig {
        name: "clock".into(),
        enabled: true,
        interval_seconds: seconds,
        action: ScheduleAction::Prompt {
            prompt: "timer prompt".into(),
        },
    };
    let late = app.create_bot_schedule(bot, config(3600)).await.unwrap();
    let early = app.create_bot_schedule(bot, config(10)).await.unwrap();
    assert_eq!(
        app.store.next_schedule(0, false).await.unwrap(),
        Some(early.next_at)
    );
    tokio::time::advance(Duration::from_millis(5)).await;
    reads(&app).await;
    tokio::time::advance(Duration::from_secs(11)).await;
    // The wall clock hasn't reached next_at. Waking must recheck before claim.
    assert!(reads(&app).await >= 1);
    app.delete_bot_schedule(bot, early.id, early.revision)
        .await
        .unwrap();
    assert_eq!(
        app.store.next_schedule(0, false).await.unwrap(),
        Some(late.next_at)
    );
    let mut disabled = late.config;
    disabled.enabled = false;
    app.update_bot_schedule(bot, late.id, disabled, late.revision)
        .await
        .unwrap();
    assert_eq!(app.store.next_schedule(0, false).await.unwrap(), None);
    tokio::time::advance(Duration::from_millis(5)).await;
    reads(&app).await;
    tokio::time::advance(Duration::from_secs(7200)).await;
    assert_eq!(reads(&app).await, 0);
    clock.abort();
    app.shutdown().await.unwrap();
}
