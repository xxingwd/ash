use super::{
    db, decode, encode, get_project, get_session, id, integer, natural, query, submit_in,
    Connection, LiveControl, OptionalExtension, Result, Row, Store, ValidatedInput,
};
use crate::schedules::{now_ms, ScheduledItem, SCAN_LIMIT};
use crate::{
    BotSchedule, ScheduleAction, ScheduleConfig, ScheduleNotificationResult, ScheduleRun,
    ScheduleRunPage, ScheduleRunStatus, ScheduleRunSummary,
};
use ash_core::{AppError, AshError, BranchId, Input, InputMode, MessageSource, SessionId};
use rusqlite::{params, Transaction};
use std::sync::Arc;
use uuid::Uuid;

const HISTORY_PAGE: u16 = 20;
const HISTORY_LIMIT: u32 = 100;

fn row(r: &Row<'_>) -> rusqlite::Result<BotSchedule> {
    Ok(BotSchedule {
        id: id(r, "id")?,
        bot_id: id(r, "bot_id")?,
        config: decode(r.get("config")?)?,
        revision: natural(r, "revision")?,
        next_at: r.get("next_at")?,
        last_run: None,
        running_at: None,
    })
}

fn summary(r: &Row<'_>) -> rusqlite::Result<ScheduleRunSummary> {
    Ok(ScheduleRunSummary {
        scheduled_at: r.get("scheduled_at")?,
        started_at: r.get("started_at")?,
        finished_at: r.get("finished_at")?,
        data: decode(r.get("result")?)?,
    })
}

fn fill_recent(c: &Connection, value: &mut BotSchedule) -> Result<()> {
    let id = value.id.to_string();
    value.last_run = c
        .query_row(
            "SELECT scheduled_at,started_at,finished_at,result FROM bot_schedule_runs
         WHERE schedule_id=?1 AND finished_at IS NOT NULL ORDER BY scheduled_at DESC LIMIT 1",
            [&id],
            summary,
        )
        .optional()
        .map_err(db)?;
    value.running_at = c.query_row(
        "SELECT scheduled_at FROM bot_schedule_runs WHERE schedule_id=?1 AND finished_at IS NULL",
        [&id], |r| r.get(0),
    ).optional().map_err(db)?;
    Ok(())
}

fn schedule(c: &Connection, bot: SessionId, id: Uuid) -> Result<BotSchedule> {
    c.query_row(
        "SELECT * FROM bot_schedules WHERE bot_id=?1 AND id=?2",
        params![bot.to_string(), id.to_string()],
        row,
    )
    .optional()
    .map_err(db)?
    .ok_or_else(|| AppError::NotFound.into())
}

fn require_bot(c: &Connection, bot: SessionId) -> Result<()> {
    let present: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM bots WHERE session_id=?1 AND NOT EXISTS(SELECT 1 FROM bot_threads WHERE session_id=?1))",
        [bot.to_string()], |r| r.get(0),
    ).map_err(db)?;
    if !present {
        return Err(AppError::NotFound.into());
    }
    Ok(())
}

fn next_occurrence(schedule: &BotSchedule, now: i64) -> (i64, i64) {
    let interval = schedule.config.interval_ms();
    let latest = now - (now - schedule.next_at) % interval;
    (latest, latest + interval)
}

fn destination(c: &Connection, flags: &LiveControl, bot: SessionId) -> Result<Option<BranchId>> {
    let session = match get_session(c, bot) {
        Ok(session) => session,
        Err(AshError::App(AppError::NotFound)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if flags.is_stopping(&session)
        || session.archived
        || get_project(c, session.project_id)?.archived
        || super::dispatch::state(c, bot)?.is_paused()
        || super::bots::bot_enabled(c, bot)? != Some(true)
    {
        return Ok(None);
    }
    Ok(Some(session.selected_branch_id))
}

// A due scan is only a hint. Revalidate the revision, clock cursor and admission inside the write.
fn advance(
    tx: &Transaction<'_>,
    flags: &LiveControl,
    value: &BotSchedule,
    now: i64,
) -> Result<Option<(i64, BranchId)>> {
    if value.next_at > now {
        return Ok(None);
    }
    let Some(branch) = destination(tx, flags, value.bot_id)? else {
        return Ok(None);
    };
    let (due, next) = next_occurrence(value, now);
    let changed = tx
        .execute(
            "UPDATE bot_schedules SET next_at=?2 WHERE id=?1 AND next_at=?3 AND revision=?4
         AND json_extract(config,'$.enabled')=1 AND NOT EXISTS (
             SELECT 1 FROM bot_schedule_runs r WHERE r.schedule_id=?1 AND r.finished_at IS NULL)",
            params![
                value.id.to_string(),
                next,
                value.next_at,
                integer(value.revision)?
            ],
        )
        .map_err(db)?;
    Ok((changed == 1).then_some((due, branch)))
}

// An occurrence never targets a different Bot or creates a session.
fn queue(
    tx: &Transaction<'_>,
    value: &BotSchedule,
    run: &mut ScheduleRunSummary,
    branch: BranchId,
    text: String,
    mode: InputMode,
) -> Result<ScheduledItem> {
    let pending: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id WHERE t.branch_id=?1 AND t.state_kind='pending' AND json_extract(i.body,'$.source.kind')='scheduled_task' AND json_extract(i.body,'$.source.schedule_id')=?2)",
        params![branch.to_string(), value.id.to_string()], |r| r.get(0),
    ).map_err(db)?;
    if pending {
        run.data.notification = ScheduleNotificationResult::Coalesced;
        return Ok(None);
    }
    let item_id = Uuid::new_v5(&value.id, &run.scheduled_at.to_be_bytes()).into();
    let (item, fresh) = submit_in(
        tx,
        branch,
        item_id,
        ValidatedInput::new(Input::user(text))?,
        MessageSource::ScheduledTask {
            schedule_id: value.id,
            scheduled_at: run.scheduled_at,
        },
        None,
        mode,
    )?;
    run.data.notification = ScheduleNotificationResult::Queued;
    if fresh {
        run.data.delivered = Some(item_id);
        run.data.branch_id = Some(branch);
    }
    Ok(fresh.then(|| Arc::new(item)))
}

fn insert_run(tx: &Transaction<'_>, schedule_id: Uuid, run: &ScheduleRunSummary) -> Result<()> {
    tx.execute(
        "INSERT INTO bot_schedule_runs(schedule_id,scheduled_at,started_at,finished_at,result) VALUES(?1,?2,?3,?4,?5)",
        params![schedule_id.to_string(), run.scheduled_at, run.started_at, run.finished_at, encode(&run.data)?],
    ).map_err(db)?;
    Ok(())
}

fn prune(tx: &Transaction<'_>, schedule_id: Uuid) -> Result<()> {
    tx.execute(
        "DELETE FROM bot_schedule_runs WHERE schedule_id=?1 AND finished_at IS NOT NULL AND scheduled_at < (
            SELECT scheduled_at FROM bot_schedule_runs WHERE schedule_id=?1 AND finished_at IS NOT NULL
            ORDER BY scheduled_at DESC LIMIT 1 OFFSET ?2)",
        params![schedule_id.to_string(), HISTORY_LIMIT-1],
    ).map_err(db)?;
    Ok(())
}

impl Store {
    pub(crate) async fn bot_schedules(&self, bot: SessionId) -> Result<Vec<BotSchedule>> {
        self.read(move |c| {
            require_bot(c, bot)?;
            let mut values = query(
                c,
                "SELECT * FROM bot_schedules WHERE bot_id=?1 ORDER BY id",
                [bot.to_string()],
                row,
            )?;
            for value in &mut values {
                fill_recent(c, value)?;
            }
            Ok(values)
        })
        .await
    }

    pub(crate) async fn bot_schedule_runs(
        &self,
        bot: SessionId,
        id: Uuid,
        before: Option<i64>,
    ) -> Result<ScheduleRunPage> {
        self.read(move |c| {
            schedule(c, bot, id)?;
            let mut runs = query(
                c,
                "SELECT scheduled_at,started_at,finished_at,result FROM bot_schedule_runs
                 WHERE schedule_id=?1 AND scheduled_at<?2 ORDER BY scheduled_at DESC LIMIT ?3",
                params![id.to_string(), before.unwrap_or(i64::MAX), HISTORY_PAGE + 1],
                summary,
            )?;
            let next_before = if runs.len() > usize::from(HISTORY_PAGE) {
                runs.pop();
                runs.last().map(|r| r.scheduled_at)
            } else {
                None
            };
            Ok(ScheduleRunPage { runs, next_before })
        })
        .await
    }

    pub(crate) async fn bot_schedule_run(
        &self,
        bot: SessionId,
        id: Uuid,
        scheduled_at: i64,
    ) -> Result<ScheduleRun> {
        self.read(move |c| {
            c.query_row(
                "SELECT r.* FROM bot_schedule_runs r JOIN bot_schedules s ON s.id=r.schedule_id
                 WHERE s.bot_id=?1 AND r.schedule_id=?2 AND r.scheduled_at=?3",
                params![bot.to_string(), id.to_string(), scheduled_at],
                |r| {
                    Ok(ScheduleRun {
                        summary: summary(r)?,
                        stdout: r.get("stdout")?,
                        stderr: r.get("stderr")?,
                    })
                },
            )
            .optional()
            .map_err(db)?
            .ok_or_else(|| AppError::NotFound.into())
        })
        .await
    }

    pub(crate) async fn create_bot_schedule(
        &self,
        bot: SessionId,
        config: ScheduleConfig,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<BotSchedule> {
        self.call(move |c| {
            let _permit = permit;
            require_bot(c, bot)?;
            let value = BotSchedule { id: Uuid::new_v4(), bot_id: bot, revision: 1, next_at: now_ms() + config.interval_ms(), config, last_run: None, running_at: None };
            c.execute("INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES(?1,?2,?3,?4,1)",
                params![value.id.to_string(), bot.to_string(), encode(&value.config)?, value.next_at]).map_err(db)?;
            Ok(value)
        }).await
    }

    pub(crate) async fn update_bot_schedule(
        &self,
        bot: SessionId,
        id: Uuid,
        config: ScheduleConfig,
        revision: u64,
        script_confirmed: bool,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<BotSchedule> {
        let control = self.control.clone();
        let tokens = self.schedule_tokens.clone();
        self.call(move |c| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let tx = c.transaction().map_err(db)?;
            let mut value = check_revision(&tx, bot, id, revision)?;
            if !script_confirmed && matches!(config.action, ScheduleAction::Script { .. }) {
                let disabling_only = value.config.enabled
                    && !config.enabled
                    && value.config.action == config.action
                    && value.config.interval_seconds == config.interval_seconds
                    && value.config.name == config.name;
                if !disabling_only {
                    return Err(AppError::Forbidden.into());
                }
            }
            if value.config.interval_seconds != config.interval_seconds
                || (!value.config.enabled && config.enabled)
            {
                value.next_at = now_ms() + config.interval_ms();
            }
            value.config = config;
            value.revision += 1;
            tx.execute(
                "UPDATE bot_schedules SET config=?2,next_at=?3,revision=?4 WHERE id=?1",
                params![
                    id.to_string(),
                    encode(&value.config)?,
                    value.next_at,
                    integer(value.revision)?
                ],
            )
            .map_err(db)?;
            fill_recent(&tx, &mut value)?;
            tx.commit().map_err(db)?;
            if let Some(token) = tokens.lock().get(&id) {
                token.cancel();
            }
            Ok(value)
        })
        .await
    }

    pub(crate) async fn delete_bot_schedule(
        &self,
        bot: SessionId,
        id: Uuid,
        revision: u64,
    ) -> Result<()> {
        let control = self.control.clone();
        let tokens = self.schedule_tokens.clone();
        self.call(move |c| {
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            check_revision(c, bot, id, revision)?;
            c.execute("DELETE FROM bot_schedules WHERE id=?1", [id.to_string()])
                .map_err(db)?;
            if let Some(token) = tokens.lock().get(&id) {
                token.cancel();
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn due_bot_schedules(
        &self,
        through: i64,
        after: Option<(i64, Uuid)>,
        include_scripts: bool,
    ) -> Result<Vec<BotSchedule>> {
        let (after_at, after_id) = after.map_or_else(
            || (i64::MIN, String::new()),
            |(at, id)| (at, id.to_string()),
        );
        self.read(move |c| query(c,
            "SELECT bs.* FROM bot_schedules bs JOIN bots b ON b.session_id=bs.bot_id JOIN sessions s ON s.id=bs.bot_id
             JOIN projects p ON p.id=s.project_id
             WHERE bs.next_at<=?1 AND (bs.next_at,bs.id)>(?2,?3)
             AND b.enabled AND NOT s.archived AND NOT p.archived AND s.dispatch_state<>'paused'
             AND json_extract(bs.config,'$.enabled')=1 AND (?4 OR json_extract(bs.config,'$.action.kind')='prompt')
             AND NOT EXISTS(SELECT 1 FROM bot_schedule_runs r WHERE r.schedule_id=bs.id AND r.finished_at IS NULL)
             ORDER BY bs.next_at,bs.id LIMIT ?5",
            params![through, after_at, after_id, include_scripts, i64::from(SCAN_LIMIT)], row)).await
    }

    pub(crate) async fn queue_scheduled_prompt(
        &self,
        value: BotSchedule,
        now: i64,
    ) -> Result<ScheduledItem> {
        let control = self.control.clone();
        let store = self.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let ScheduleAction::Prompt { prompt } = &value.config.action else {
                return Err(AppError::Conflict.into());
            };
            let Some((due, branch)) = advance(&tx, &flags, &value, now)? else {
                return Ok(None);
            };
            let mut run = ScheduleRun::new(due, ScheduleRunStatus::Succeeded).summary;
            let item = queue(
                &tx,
                &value,
                &mut run,
                branch,
                prompt.clone(),
                InputMode::Followup,
            )?;
            insert_run(&tx, value.id, &run)?;
            prune(&tx, value.id)?;
            tx.commit().map_err(db)?;
            if let Some(item) = &item {
                store.notify_input(item.session_id, true);
            }
            Ok(item)
        })
        .await
    }

    pub(crate) async fn claim_scheduled_script(
        &self,
        value: BotSchedule,
        now: i64,
    ) -> Result<Option<(i64, ash_core::CancellationToken)>> {
        let tokens = self.schedule_tokens.clone();
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let Some((due, _)) = advance(&tx, &flags, &value, now)? else {
                return Ok(None);
            };
            let mut run = ScheduleRun::new(due, ScheduleRunStatus::Running).summary;
            run.started_at = Some(now_ms());
            insert_run(&tx, value.id, &run)?;
            tx.commit().map_err(db)?;
            let token = ash_core::CancellationToken::new();
            tokens.lock().insert(value.id, token.clone());
            Ok(Some((due, token)))
        })
        .await
    }

    pub(crate) async fn finish_scheduled_script(
        &self,
        started: BotSchedule,
        mut run: ScheduleRun,
        allow_notification: bool,
    ) -> Result<ScheduledItem> {
        let control = self.control.clone();
        let store = self.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let current = match schedule(&tx, started.bot_id, started.id) {
                Ok(value) => value,
                Err(AshError::App(AppError::NotFound)) => return Ok(None),
                Err(error) => return Err(error),
            };
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_schedule_runs WHERE schedule_id=?1 AND scheduled_at=?2 AND finished_at IS NULL)",
                params![started.id.to_string(), run.summary.scheduled_at], |r| r.get(0),
            ).map_err(db)?;
            if !active { return Ok(None); }
            let ScheduleAction::Script { notify, .. } = started.config.action else { return Err(AppError::Conflict.into()); };
            let mut item = None;
            if let Some(mode) = notify.mode() {
                run.summary.data.notification = if !allow_notification || !current.config.enabled || current.revision != started.revision {
                    ScheduleNotificationResult::Suppressed
                } else {
                    ScheduleNotificationResult::NoEligibleOutput
                };
                if run.summary.data.notification != ScheduleNotificationResult::Suppressed && run.summary.data.status == ScheduleRunStatus::Succeeded && !run.stdout.trim().is_empty() {
                    if let Some(branch) = destination(&tx, &flags, current.bot_id)? {
                        item = queue(&tx, &current, &mut run.summary, branch, run.stdout.clone(), mode)?;
                    } else {
                        run.summary.data.notification = ScheduleNotificationResult::Suppressed;
                    }
                }
            }
            tx.execute(
                "UPDATE bot_schedule_runs SET finished_at=?3,result=?4,stdout=?5,stderr=?6,started_at=COALESCE(?7,started_at) WHERE schedule_id=?1 AND scheduled_at=?2",
                params![started.id.to_string(), run.summary.scheduled_at, run.summary.finished_at, encode(&run.summary.data)?, run.stdout, run.stderr, run.summary.started_at],
            ).map_err(db)?;
            prune(&tx, started.id)?;
            tx.commit().map_err(db)?;
            if let Some(item) = &item {
                store.notify_input(item.session_id, true);
            }
            Ok(item)
        }).await
    }

    pub(crate) async fn recover_bot_schedules(&self) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let schedules: Vec<Uuid> = query(&tx, "SELECT schedule_id FROM bot_schedule_runs WHERE finished_at IS NULL", [], |r| id(r, "schedule_id"))?;
            tx.execute(
                "UPDATE bot_schedule_runs SET finished_at=?1, result=json_set(result,'$.status','interrupted','$.notification','suppressed') WHERE finished_at IS NULL",
                [now_ms()],
            ).map_err(db)?;
            for id in schedules { prune(&tx, id)?; }
            tx.commit().map_err(db)
        }).await
    }
}

fn check_revision(c: &Connection, bot: SessionId, id: Uuid, revision: u64) -> Result<BotSchedule> {
    let value = schedule(c, bot, id)?;
    if value.revision != revision {
        return Err(AppError::Conflict.into());
    }
    Ok(value)
}
