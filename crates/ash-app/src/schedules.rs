//! Bot-owned automation; the existing Runtime is the sole admission authority.
use crate::{runtime::Runtime, storage::Result, App, Session};
use ash_core::{AppError, AshError, CancellationToken, InputMode, Item, SessionId};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::task::{Id, JoinError, JoinSet};
use uuid::Uuid;

mod script;

const MAX_TASK_TEXT: usize = 32 * 1024;
const MAX_RUNNING_SCRIPTS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleConfig {
    pub name: String,
    pub enabled: bool,
    pub interval_seconds: u32,
    pub action: ScheduleAction,
}

impl ScheduleConfig {
    fn validate(&mut self) -> Result<usize> {
        self.name = self.name.trim().to_owned();
        if self.name.is_empty() || self.name.len() > 120 || self.interval_seconds == 0 {
            return Err(AshError::Config(
                "定时任务需要名称（最多 120 字节）和至少一秒的间隔".into(),
            ));
        }
        let text = match &self.action {
            ScheduleAction::Prompt { prompt } => prompt,
            ScheduleAction::Script { script, .. } => script,
        };
        if text.trim().is_empty() || text.contains('\0') {
            return Err(AshError::Config("提示词或脚本必须为非空文本".into()));
        }
        if text.len() > MAX_TASK_TEXT {
            return Err(AppError::PayloadTooLarge.into());
        }
        Ok(self.name.len() + text.len())
    }

    pub(crate) fn interval_ms(&self) -> i64 {
        i64::from(self.interval_seconds) * 1000
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleAction {
    Prompt {
        prompt: String,
    },
    Script {
        script: String,
        #[serde(default)]
        notify: ScheduleNotification,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleNotification {
    #[default]
    None,
    Inject,
    Followup,
}

impl ScheduleNotification {
    pub(crate) fn mode(self) -> Option<InputMode> {
        match self {
            Self::None => None,
            Self::Inject => Some(InputMode::Inject),
            Self::Followup => Some(InputMode::Followup),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BotSchedule {
    pub id: Uuid,
    pub bot_id: SessionId,
    pub revision: u64,
    pub config: ScheduleConfig,
    /// Unix milliseconds, including when the task is disabled.
    pub next_at: i64,
    pub last_run: Option<ScheduleRun>,
    pub running_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleRun {
    pub scheduled_at: i64,
    pub finished_at: i64,
    pub status: ScheduleRunStatus,
    pub delivered: Option<ash_core::ItemId>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stdout: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    Queued,
    Coalesced,
    Succeeded,
    Failed,
    Interrupted,
}

impl ScheduleRun {
    pub(crate) fn new(scheduled_at: i64, status: ScheduleRunStatus) -> Self {
        Self {
            scheduled_at,
            finished_at: now_ms(),
            status,
            delivered: None,
            stdout: String::new(),
            stderr: String::new(),
            error: None,
        }
    }
}

pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl App {
    pub async fn bot_schedules(&self, bot: SessionId) -> Result<Vec<BotSchedule>> {
        self.ensure_open()?;
        self.store.bot_schedules(bot).await
    }

    pub async fn create_bot_schedule(
        &self,
        bot: SessionId,
        mut config: ScheduleConfig,
    ) -> Result<BotSchedule> {
        self.ensure_open()?;
        let permit = self.write_budget(config.validate()?)?;
        self.store.create_bot_schedule(bot, config, permit).await
    }

    pub async fn update_bot_schedule(
        &self,
        bot: SessionId,
        id: Uuid,
        mut config: ScheduleConfig,
        revision: u64,
    ) -> Result<BotSchedule> {
        self.ensure_open()?;
        let permit = self.write_budget(config.validate()?)?;
        self.store
            .update_bot_schedule(bot, id, config, revision, permit)
            .await
    }

    pub async fn delete_bot_schedule(&self, bot: SessionId, id: Uuid, revision: u64) -> Result<()> {
        self.ensure_open()?;
        self.store.delete_bot_schedule(bot, id, revision).await
    }
}

struct Running {
    schedule: BotSchedule,
    scheduled_at: i64,
    cancel: CancellationToken,
}

#[derive(Default)]
pub(crate) struct ScheduleRuns {
    jobs: JoinSet<ScheduleRun>,
    running: HashMap<Id, Running>,
}

impl ScheduleRuns {
    fn has_capacity(&self) -> bool {
        self.running.len() < MAX_RUNNING_SCRIPTS
    }

    fn start(
        &mut self,
        schedule: BotSchedule,
        scheduled_at: i64,
        command: String,
        directory: PathBuf,
        cancel: CancellationToken,
    ) {
        let job = self.jobs.spawn(script::run(
            scheduled_at,
            command,
            directory,
            cancel.clone(),
        ));
        self.running.insert(
            job.id(),
            Running {
                schedule,
                scheduled_at,
                cancel,
            },
        );
    }

    pub(crate) fn cancel_bot(&self, bot_id: SessionId) {
        for job in self
            .running
            .values()
            .filter(|job| job.schedule.bot_id == bot_id)
        {
            job.cancel.cancel();
        }
    }

    pub(crate) fn cancel_all(&self) {
        for job in self.running.values() {
            job.cancel.cancel();
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub(crate) async fn join(
        &mut self,
    ) -> Option<std::result::Result<(Id, ScheduleRun), JoinError>> {
        self.jobs.join_next_with_id().await
    }
}

impl Runtime {
    pub(crate) async fn tick_schedules(&mut self) -> Result<()> {
        let now = now_ms();
        for schedule in self
            .store
            .due_bot_schedules(now, self.bot_schedules.has_capacity())
            .await?
        {
            let session = self.store.session(schedule.bot_id).await?;
            if self.is_stopping(&session)
                || self.store.dispatch_state(session.id).await?.is_paused()
            {
                continue;
            }
            match &schedule.config.action {
                ScheduleAction::Prompt { .. } => {
                    if let Some(item) = self
                        .store
                        .queue_scheduled_prompt(schedule, session.selected_branch_id, now)
                        .await?
                    {
                        self.publish_agent_input(&session, item, true).await?;
                    }
                }
                ScheduleAction::Script { script, .. } if self.bot_schedules.has_capacity() => {
                    let command = script.clone();
                    let directory = self.store.workspace(session.id).await?.directory;
                    if let Some((scheduled_at, cancel)) = self
                        .store
                        .claim_scheduled_script(schedule.clone(), now)
                        .await?
                    {
                        self.bot_schedules.start(
                            schedule,
                            scheduled_at,
                            command,
                            directory,
                            cancel,
                        );
                    }
                }
                ScheduleAction::Script { .. } => {}
            }
        }
        Ok(())
    }

    pub(crate) async fn finish_schedule(
        &mut self,
        result: std::result::Result<(Id, ScheduleRun), JoinError>,
    ) -> Result<()> {
        let id = match &result {
            Ok((id, _)) => *id,
            Err(error) => error.id(),
        };
        let Some(job) = self.bot_schedules.running.remove(&id) else {
            return Ok(());
        };
        self.store.schedule_tokens.lock().remove(&job.schedule.id);
        let run = match result {
            Ok((_, run)) if !job.cancel.is_cancelled() => run,
            _ => ScheduleRun::new(job.scheduled_at, ScheduleRunStatus::Interrupted),
        };
        let session = match self.store.session(job.schedule.bot_id).await {
            Ok(session) => Some(session),
            Err(AshError::App(AppError::NotFound)) => None,
            Err(error) => return Err(error),
        };
        let target = match session.as_ref() {
            Some(session)
                if !self.is_stopping(session)
                    && !self.store.dispatch_state(session.id).await?.is_paused() =>
            {
                Some(session)
            }
            _ => None,
        };
        if let (Some(session), Some(item)) = (
            target,
            self.store
                .finish_scheduled_script(
                    job.schedule,
                    run,
                    target.map(|s: &Session| s.selected_branch_id),
                )
                .await?,
        ) {
            self.publish_agent_input(session, item, true).await?;
        }
        Ok(())
    }
}

pub(crate) type ScheduledItem = Option<Arc<Item>>;
