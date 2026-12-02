use super::{
    db, decode, encode, get_session, id, integer, natural, query, submit_in, Connection,
    OptionalExtension, Result, Row, Store,
};
use crate::schedules::{now_ms, ScheduledItem};
use crate::{BotSchedule, ScheduleAction, ScheduleConfig, ScheduleRun, ScheduleRunStatus};
use ash_core::{AppError, BranchId, Input, InputMode, MessageSource, SessionId};
use rusqlite::params;
use std::sync::Arc;
use uuid::Uuid;

const SCAN_LIMIT: i64 = 32;

fn row(r: &Row<'_>) -> rusqlite::Result<BotSchedule> {
    Ok(BotSchedule {
        id: id(r, "id")?,
        bot_id: id(r, "bot_id")?,
        config: decode(r.get("config")?)?,
        revision: natural(r, "revision")?,
        next_at: r.get("next_at")?,
        last_run: r
            .get::<_, Option<String>>("last_run")?
            .map(decode)
            .transpose()?,
        running_at: r.get("running_at")?,
    })
}

fn schedule(c: &Connection, bot: SessionId, id: Uuid) -> Result<Option<BotSchedule>> {
    c.query_row(
        "SELECT * FROM bot_schedules WHERE bot_id=?1 AND id=?2",
        params![bot.to_string(), id.to_string()],
        row,
    )
    .optional()
    .map_err(db)
}

fn require_bot(c: &Connection, bot: SessionId) -> Result<()> {
    let present: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM bots WHERE session_id=?1 AND NOT EXISTS (SELECT 1 FROM bot_threads WHERE session_id=?1))",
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

/// An occurrence never targets a different bot or creates a session. If a tick
/// is still queued on this branch, it represents the same periodic check.
fn queue(
    tx: &rusqlite::Transaction<'_>,
    schedule: &BotSchedule,
    run: &mut ScheduleRun,
    branch: BranchId,
    text: String,
    mode: InputMode,
) -> Result<ScheduledItem> {
    let pending: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns t JOIN items i ON i.id=t.first_item_id WHERE t.branch_id=?1 AND t.state_kind='pending' AND json_extract(i.body,'$.source.kind')='scheduled_task' AND json_extract(i.body,'$.source.schedule_id')=?2)",
        params![branch.to_string(), schedule.id.to_string()], |r| r.get(0),
    ).map_err(db)?;
    if pending {
        run.status = ScheduleRunStatus::Coalesced;
        return Ok(None);
    }
    let item_id = Uuid::new_v5(&schedule.id, &run.scheduled_at.to_be_bytes()).into();
    let (item, fresh) = submit_in(
        tx,
        branch,
        item_id,
        Input::user(text),
        MessageSource::ScheduledTask {
            schedule_id: schedule.id,
            scheduled_at: run.scheduled_at,
        },
        None,
        mode,
    )?;
    run.delivered = Some(item_id);
    Ok(fresh.then(|| Arc::new(item)))
}

impl Store {
    pub(crate) async fn bot_schedules(&self, bot: SessionId) -> Result<Vec<BotSchedule>> {
        self.read(move |c| {
            require_bot(c, bot)?;
            query(
                c,
                "SELECT * FROM bot_schedules WHERE bot_id=?1 ORDER BY id",
                [bot.to_string()],
                row,
            )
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
            let schedule = BotSchedule { id: Uuid::new_v4(), bot_id: bot, revision: 1, next_at: now_ms() + config.interval_ms(), config, last_run: None, running_at: None };
            c.execute("INSERT INTO bot_schedules(id,bot_id,config,next_at,revision) VALUES(?1,?2,?3,?4,1)",
                params![schedule.id.to_string(), bot.to_string(), encode(&schedule.config)?, schedule.next_at]).map_err(db)?;
            Ok(schedule)
        }).await
    }

    pub(crate) async fn update_bot_schedule(
        &self,
        bot: SessionId,
        id: Uuid,
        config: ScheduleConfig,
        revision: u64,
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
            let mut value = check_revision(c, bot, id, revision)?;
            if value.config != config {
                if value.config.interval_seconds != config.interval_seconds
                    || (!value.config.enabled && config.enabled)
                {
                    value.next_at = now_ms() + config.interval_ms();
                }
                value.config = config;
            }
            value.revision += 1;
            c.execute(
                "UPDATE bot_schedules SET config=?2,next_at=?3,revision=?4 WHERE id=?1",
                params![
                    id.to_string(),
                    encode(&value.config)?,
                    value.next_at,
                    integer(value.revision)?
                ],
            )
            .map_err(db)?;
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
        now: i64,
        include_scripts: bool,
    ) -> Result<Vec<BotSchedule>> {
        self.call(move |c| query(c,
            "SELECT bs.* FROM bot_schedules bs JOIN bots b ON b.session_id=bs.bot_id JOIN sessions s ON s.id=bs.bot_id
             JOIN projects p ON p.id=s.project_id
             WHERE bs.next_at<=?1 AND bs.running_at IS NULL AND b.enabled AND NOT s.archived AND NOT p.archived
             AND json_extract(bs.config,'$.enabled')=1 AND (?2 OR json_extract(bs.config,'$.action.kind')='prompt')
             ORDER BY bs.next_at,bs.id LIMIT ?3",
            params![now, include_scripts, SCAN_LIMIT], row)).await
    }

    pub(crate) async fn queue_scheduled_prompt(
        &self,
        schedule: BotSchedule,
        branch: BranchId,
        now: i64,
    ) -> Result<ScheduledItem> {
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let Some(current) = self::schedule(&tx, schedule.bot_id, schedule.id)? else {
                return Ok(None);
            };
            let session = get_session(&tx, schedule.bot_id)?;
            if current.revision != schedule.revision
                || current.next_at != schedule.next_at
                || current.running_at.is_some()
                || !current.config.enabled
                || current.next_at > now
                || session.selected_branch_id != branch
                || flags.is_stopping(&session)
                || super::dispatch::state(&tx, session.id)?.is_paused()
                || super::bots::bot_enabled(&tx, session.id)? != Some(true)
                || !writable_session(&tx, session.id)?
            {
                return Ok(None);
            }
            let (due, next) = next_occurrence(&schedule, now);
            let mut run = ScheduleRun::new(due, ScheduleRunStatus::Queued);
            let ScheduleAction::Prompt { prompt } = &schedule.config.action else {
                return Err(AppError::Conflict.into());
            };
            let item = queue(
                &tx,
                &schedule,
                &mut run,
                branch,
                prompt.clone(),
                InputMode::Followup,
            )?;
            tx.execute(
                "UPDATE bot_schedules SET next_at=?2,last_run=?3 WHERE id=?1",
                params![schedule.id.to_string(), next, encode(&run)?],
            )
            .map_err(db)?;
            tx.commit().map_err(db)?;
            Ok(item)
        })
        .await
    }

    pub(crate) async fn claim_scheduled_script(
        &self,
        schedule: BotSchedule,
        now: i64,
    ) -> Result<Option<(i64, ash_core::CancellationToken)>> {
        let tokens = self.schedule_tokens.clone();
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let session = get_session(c, schedule.bot_id)?;
            if flags.is_stopping(&session) || super::dispatch::state(c, session.id)?.is_paused() || super::bots::bot_enabled(c, session.id)? != Some(true) || !writable_session(c, session.id)? { return Ok(None); }
            let (due, next) = next_occurrence(&schedule, now);
            let changed = c.execute("UPDATE bot_schedules SET next_at=?2,running_at=?3 WHERE id=?1 AND running_at IS NULL AND next_at=?4 AND revision=?5",
                params![schedule.id.to_string(), next, due, schedule.next_at, integer(schedule.revision)?]).map_err(db)?;
            if changed == 0 { return Ok(None); }
            let token = ash_core::CancellationToken::new();
            tokens.lock().insert(schedule.id, token.clone());
            Ok(Some((due, token)))
        }).await
    }

    pub(crate) async fn finish_scheduled_script(
        &self,
        started: BotSchedule,
        mut run: ScheduleRun,
        branch: Option<BranchId>,
    ) -> Result<ScheduledItem> {
        let control = self.control.clone();
        self.call(move |c| {
            let flags = control.read();
            let tx = c.transaction().map_err(db)?;
            let Some(current) = schedule(&tx, started.bot_id, started.id)? else {
                return Ok(None);
            };
            if current.running_at != Some(run.scheduled_at) {
                return Ok(None);
            }
            if current.revision != started.revision {
                run = ScheduleRun::new(run.scheduled_at, ScheduleRunStatus::Interrupted);
            }
            let mut item = None;
            if let (Some(branch), ScheduleAction::Script { notify, .. }) =
                (branch, &current.config.action)
            {
                let owner = get_session(&tx, current.bot_id)?;
                if owner.selected_branch_id == branch
                    && !flags.is_stopping(&owner)
                    && !super::dispatch::state(&tx, owner.id)?.is_paused()
                    && current.config.enabled
                    && current.revision == started.revision
                    && run.status == ScheduleRunStatus::Succeeded
                    && !run.stdout.trim().is_empty()
                    && super::bots::bot_enabled(&tx, current.bot_id)? == Some(true)
                    && writable_session(&tx, current.bot_id)?
                {
                    if let Some(mode) = notify.mode() {
                        let text = run.stdout.clone();
                        item = queue(&tx, &current, &mut run, branch, text, mode)?;
                    }
                }
            }
            tx.execute(
                "UPDATE bot_schedules SET running_at=NULL,last_run=?2 WHERE id=?1",
                params![current.id.to_string(), encode(&run)?],
            )
            .map_err(db)?;
            tx.commit().map_err(db)?;
            Ok(item)
        })
        .await
    }

    pub(crate) async fn recover_bot_schedules(&self) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            let running = query(
                &tx,
                "SELECT id,running_at FROM bot_schedules WHERE running_at IS NOT NULL",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )?;
            for (id, at) in running {
                tx.execute(
                    "UPDATE bot_schedules SET running_at=NULL,last_run=?2 WHERE id=?1",
                    params![
                        id,
                        encode(&ScheduleRun::new(at, ScheduleRunStatus::Interrupted))?
                    ],
                )
                .map_err(db)?;
            }
            tx.commit().map_err(db)
        })
        .await
    }
}

fn check_revision(c: &Connection, bot: SessionId, id: Uuid, revision: u64) -> Result<BotSchedule> {
    let value = schedule(c, bot, id)?.ok_or(AppError::NotFound)?;
    if value.revision != revision {
        return Err(AppError::Conflict.into());
    }
    Ok(value)
}

fn writable_session(c: &Connection, bot: SessionId) -> Result<bool> {
    let session = get_session(c, bot)?;
    Ok(!session.archived && !super::get_project(c, session.project_id)?.archived)
}
