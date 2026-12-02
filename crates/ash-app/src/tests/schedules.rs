use super::{open, Fake};
use crate::{
    App, BotConfiguration, BotProfile, BotSchedule, CreateBot, ScheduleAction, ScheduleConfig,
    ScheduleNotification, ScheduleRunStatus,
};
use ash_core::{
    InputMode, ItemBody, MessageSource, ModelClient, ModelEvent, ModelRequest, ModelStream,
    ProjectId, ProtocolError, SessionId, StopReason, ToolCallId,
};
use std::{sync::Arc, time::Duration};

async fn bot(app: &App, workspaces: Vec<ProjectId>) -> SessionId {
    let id = SessionId::new();
    app.create_bot(CreateBot {
        id,
        config: BotConfiguration {
            name: "协调 Bot".into(),
            model: Some("p/m".into()),
            profile: BotProfile::builtin().unwrap(),
            allowed_projects: workspaces,
            enabled: true,
        },
    })
    .await
    .unwrap();
    id
}

fn every_second(action: ScheduleAction) -> ScheduleConfig {
    ScheduleConfig {
        name: "定时任务".into(),
        enabled: true,
        interval_seconds: 1,
        action,
    }
}

async fn wait_for_schedule(
    app: &App,
    bot: SessionId,
    schedule: &BotSchedule,
    predicate: impl Fn(&BotSchedule) -> bool,
) -> BotSchedule {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let value = app
                .bot_schedules(bot)
                .await
                .unwrap()
                .into_iter()
                .find(|s| s.id == schedule.id)
                .unwrap();
            if predicate(&value) {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

struct Coordinator(ProjectId);

impl ModelClient for Coordinator {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let text = input.text();
        let events = if text.contains("<scheduled_task ")
            && !items.iter().any(|item| item.tool_call().is_some())
        {
            assert!(text.contains("check one project"));
            assert!(!text.contains("request_id="));
            vec![Ok(ModelEvent::ToolCall {
                id: ToolCallId::new(), name: "spawn_agent".into(), arguments: serde_json::json!({"name": "check", "message": "check workspace", "workspace": self.0}).to_string(),
            }), Ok(ModelEvent::Stop(StopReason::EndTurn))]
        } else {
            vec![
                Ok(ModelEvent::Text("ok".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ]
        };
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

#[tokio::test]
async fn scheduled_prompt_wakes_only_the_bot_main_and_can_delegate_to_a_project() {
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let app = open(data.path(), Fake::new(false)).await;
    let project = app
        .create_project(workspace.path().into(), None)
        .await
        .unwrap();
    app.shutdown().await.unwrap();
    let app = open(data.path(), Arc::new(Coordinator(project.id))).await;
    let bot = bot(&app, vec![project.id]).await;
    let schedule = app
        .create_bot_schedule(
            bot,
            every_second(ScheduleAction::Prompt {
                prompt: "check one project".into(),
            }),
        )
        .await
        .unwrap();
    let entry = wait_for_schedule(&app, bot, &schedule, |s| {
        s.last_run
            .as_ref()
            .is_some_and(|run| run.delivered.is_some())
    })
    .await;
    app.delete_bot_schedule(bot, schedule.id, schedule.revision)
        .await
        .unwrap();
    let run = entry.last_run.unwrap();
    let input = app.item(run.delivered.unwrap()).await.unwrap();
    assert_eq!(input.session_id, bot);
    assert!(
        matches!(&input.body, ItemBody::Message { source: MessageSource::ScheduledTask { schedule_id, scheduled_at }, submission: Some(submission), .. } if *schedule_id == schedule.id && *scheduled_at == run.scheduled_at && submission.original_mode == InputMode::Followup)
    );
    app.drain(bot).await.unwrap();
    let views = app.sessions(None, Some(bot)).await.unwrap();
    assert_eq!(views.len(), 2);
    let child = views
        .iter()
        .find(|view| view.session.parent_id == Some(bot))
        .unwrap();
    assert_eq!(
        app.workspace(child.session.id).await.unwrap().id,
        project.id
    );
    assert!(app.bot(bot).await.unwrap().threads.is_empty());
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
fn script(text: &str, notify: ScheduleNotification) -> ScheduleConfig {
    every_second(ScheduleAction::Script {
        script: text.into(),
        notify,
    })
}

#[cfg(unix)]
#[tokio::test]
async fn scripts_record_results_but_only_nonempty_success_can_deliver() {
    use ScheduleNotification::{Followup, Inject, None};
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let bot = bot(&app, vec![]).await;
    let cases = [
        ("printf silent", None),
        ("printf '  '", Followup),
        ("printf failed; exit 10", Followup),
        ("printf queued", Inject),
    ];
    let mut schedules = Vec::new();
    for (command, notify) in cases {
        schedules.push(
            app.create_bot_schedule(bot, script(command, notify))
                .await
                .unwrap(),
        );
    }
    let mut results = Vec::new();
    for (index, schedule) in schedules.iter().enumerate() {
        let result = wait_for_schedule(&app, bot, schedule, |s| s.last_run.is_some()).await;
        if index == 3 {
            let next = wait_for_schedule(&app, bot, schedule, |s| {
                s.last_run
                    .as_ref()
                    .is_some_and(|run| run.status == ScheduleRunStatus::Coalesced)
            })
            .await;
            assert!(next.last_run.unwrap().delivered.is_none());
        }
        app.delete_bot_schedule(bot, schedule.id, schedule.revision)
            .await
            .unwrap();
        results.push(result.last_run.unwrap());
    }
    assert_eq!(results[0].stdout, "silent");
    assert_eq!(results[2].status, ScheduleRunStatus::Failed);
    assert!(results[..3].iter().all(|run| run.delivered.is_none()));
    let pending = app.session(bot).await.unwrap();
    assert_eq!(pending.queued, 1);
    assert!(!pending.dispatch_enabled);
    let item = app.item(results[3].delivered.unwrap()).await.unwrap();
    assert!(
        matches!(&item.body, ItemBody::Message { submission: Some(submission), .. } if submission.original_mode == InputMode::Inject)
    );
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn followup_script_wakes_main_but_stop_revokes_late_notification() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let bot = bot(&app, vec![]).await;
    let successful = app
        .create_bot_schedule(
            bot,
            script("printf success", ScheduleNotification::Followup),
        )
        .await
        .unwrap();
    let completed = wait_for_schedule(&app, bot, &successful, |s| {
        s.last_run
            .as_ref()
            .is_some_and(|run| run.delivered.is_some())
    })
    .await;
    app.delete_bot_schedule(bot, successful.id, successful.revision)
        .await
        .unwrap();
    app.drain(bot).await.unwrap();
    let item = app
        .item(completed.last_run.unwrap().delivered.unwrap())
        .await
        .unwrap();
    assert!(matches!(
        app.turn(item.turn_id).await.unwrap().state,
        ash_core::TurnState::Finished { .. }
    ));

    let running = app
        .create_bot_schedule(
            bot,
            script("sleep 20; printf too-late", ScheduleNotification::Followup),
        )
        .await
        .unwrap();
    let first = wait_for_schedule(&app, bot, &running, |s| s.running_at.is_some()).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let later = app.bot_schedules(bot).await.unwrap().pop().unwrap();
    assert_eq!(later.running_at, first.running_at);
    assert_eq!(later.next_at, first.next_at);
    app.stop(bot).await.unwrap();
    let result = wait_for_schedule(&app, bot, &running, |s| s.last_run.is_some()).await;
    let run = result.last_run.unwrap();
    assert_eq!(run.status, ScheduleRunStatus::Interrupted);
    assert!(run.delivered.is_none());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let still_stopped = app.bot_schedules(bot).await.unwrap().pop().unwrap();
    assert_eq!(still_stopped.next_at, result.next_at);
    assert!(still_stopped.running_at.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_coalesces_missed_periods_and_does_not_replay_a_claimed_script() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let bot = bot(&app, vec![]).await;
    let pending = app
        .create_bot_schedule(
            bot,
            ScheduleConfig {
                interval_seconds: 3600,
                ..every_second(ScheduleAction::Prompt {
                    prompt: "missed check".into(),
                })
            },
        )
        .await
        .unwrap();
    let interrupted = app
        .create_bot_schedule(
            bot,
            ScheduleConfig {
                interval_seconds: 3600,
                ..every_second(ScheduleAction::Script {
                    script: "printf must-not-run".into(),
                    notify: ScheduleNotification::Followup,
                })
            },
        )
        .await
        .unwrap();
    app.shutdown().await.unwrap();

    let now = crate::schedules::now_ms();
    let last_due = now - 1000;
    {
        let db = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
        db.execute(
            "UPDATE bot_schedules SET next_at=?1 WHERE id=?2",
            rusqlite::params![last_due - 5 * 3_600_000, pending.id.to_string()],
        )
        .unwrap();
        db.execute(
            "UPDATE bot_schedules SET next_at=?1,running_at=?2 WHERE id=?3",
            rusqlite::params![last_due + 3_600_000, last_due, interrupted.id.to_string()],
        )
        .unwrap();
    }
    let app = open(dir.path(), Fake::new(false)).await;
    let prompt = wait_for_schedule(&app, bot, &pending, |s| s.last_run.is_some()).await;
    assert_eq!(prompt.next_at, last_due + 3_600_000);
    assert_eq!(prompt.last_run.unwrap().scheduled_at, last_due);
    let script = wait_for_schedule(&app, bot, &interrupted, |s| s.last_run.is_some()).await;
    assert!(script.running_at.is_none());
    assert_eq!(script.next_at, last_due + 3_600_000);
    let run = script.last_run.unwrap();
    assert_eq!(run.status, ScheduleRunStatus::Interrupted);
    assert!(run.delivered.is_none());
    app.drain(bot).await.unwrap();
    app.shutdown().await.unwrap();

    let app = open(dir.path(), Fake::new(false)).await;
    let history = app.export_history(bot).await.unwrap();
    let scheduled_items = history
        .iter()
        .flat_map(|(_, items)| items)
        .filter(|item| {
            matches!(
                item.body,
                ItemBody::Message {
                    source: MessageSource::ScheduledTask { .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(scheduled_items, 1);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn updating_a_claimed_script_cancels_its_token_before_it_is_spawned() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let bot = bot(&app, vec![]).await;
    let config = every_second(ScheduleAction::Script {
        script: "printf stale".into(),
        notify: ScheduleNotification::Followup,
    });
    let schedule = app.create_bot_schedule(bot, config.clone()).await.unwrap();
    let (scheduled_at, token) = app
        .store
        .claim_scheduled_script(schedule.clone(), schedule.next_at)
        .await
        .unwrap()
        .unwrap();
    assert!(app
        .update_bot_schedule(bot, schedule.id, config.clone(), schedule.revision + 1)
        .await
        .is_err());
    assert!(!token.is_cancelled());
    app.update_bot_schedule(bot, schedule.id, config, schedule.revision)
        .await
        .unwrap();
    assert!(token.is_cancelled());
    let mut run = crate::ScheduleRun::new(scheduled_at, ScheduleRunStatus::Succeeded);
    run.stdout = "stale".into();
    let branch = app.session(bot).await.unwrap().session.selected_branch_id;
    assert!(app
        .store
        .finish_scheduled_script(schedule.clone(), run, Some(branch))
        .await
        .unwrap()
        .is_none());
    let current = app.bot_schedules(bot).await.unwrap().pop().unwrap();
    assert_eq!(
        current.last_run.unwrap().status,
        ScheduleRunStatus::Interrupted
    );
    app.store.schedule_tokens.lock().remove(&schedule.id);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stale_prompt_snapshot_cannot_queue_after_update_or_delete() {
    let dir = tempfile::tempdir().unwrap();
    let app = open(dir.path(), Fake::new(false)).await;
    let bot = bot(&app, vec![]).await;
    let config = every_second(ScheduleAction::Prompt {
        prompt: "old".into(),
    });
    let schedule = app.create_bot_schedule(bot, config.clone()).await.unwrap();
    let branch = app.session(bot).await.unwrap().session.selected_branch_id;
    let changed = app
        .update_bot_schedule(bot, schedule.id, config, schedule.revision)
        .await
        .unwrap();
    assert!(app
        .store
        .queue_scheduled_prompt(schedule.clone(), branch, schedule.next_at)
        .await
        .unwrap()
        .is_none());
    app.delete_bot_schedule(bot, changed.id, changed.revision)
        .await
        .unwrap();
    assert!(app
        .store
        .queue_scheduled_prompt(changed, branch, schedule.next_at)
        .await
        .unwrap()
        .is_none());
    assert_eq!(app.session(bot).await.unwrap().queued, 0);
    app.shutdown().await.unwrap();
}
