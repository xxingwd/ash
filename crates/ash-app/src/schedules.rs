//! Bot-owned automation. Store admits occurrences; Runtime owns live scripts.
use crate::{runtime::Runtime, storage::Result, App};
use ash_core::{AppError, AshError, BranchId, CancellationToken, InputMode, ItemId, SessionId};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf};
use tokio::task::{Id, JoinError, JoinSet};
use uuid::Uuid;

mod script;

#[cfg(test)]
#[path = "schedule_runtime_tests.rs"]
mod runtime_tests;

const MAX_TASK_TEXT: usize = 32 * 1024;
const MAX_RUNNING_SCRIPTS: usize = 4;
const DEFAULT_TIMEOUT_SECONDS: u32 = 30;
pub(crate) const SCAN_LIMIT: u16 = 32;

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
            ScheduleAction::Script {
                script,
                timeout_seconds,
                ..
            } => {
                if *timeout_seconds == Some(0) {
                    return Err(AshError::Config("脚本超时必须大于零".into()));
                }
                script
            }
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
        #[serde(default = "default_timeout")]
        timeout_seconds: Option<u32>,
    },
}

fn default_timeout() -> Option<u32> {
    Some(DEFAULT_TIMEOUT_SECONDS)
}

pub(crate) fn bash_path() -> Result<PathBuf> {
    let path = std::env::var_os("ASH_SCHEDULE_BASH")
        .map_or_else(|| PathBuf::from("/bin/bash"), PathBuf::from);
    if !path.is_absolute() {
        return Err(AshError::Config("ASH_SCHEDULE_BASH 必须是绝对路径".into()));
    }
    Ok(path)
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
    pub last_run: Option<ScheduleRunSummary>,
    pub running_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRunPage {
    pub runs: Vec<ScheduleRunSummary>,
    pub next_before: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRun {
    #[serde(flatten)]
    pub summary: ScheduleRunSummary,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRunSummary {
    pub scheduled_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    #[serde(flatten)]
    pub data: ScheduleRunResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleRunResult {
    pub status: ScheduleRunStatus,
    pub notification: ScheduleNotificationResult,
    pub delivered: Option<ItemId>,
    pub branch_id: Option<BranchId>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub duration_ms: Option<u64>,
    pub error: Option<String>,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleRunStatus {
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleNotificationResult {
    None,
    NoEligibleOutput,
    Queued,
    Coalesced,
    Suppressed,
    Unknown,
}

impl ScheduleRun {
    pub(crate) fn new(scheduled_at: i64, status: ScheduleRunStatus) -> Self {
        Self {
            summary: ScheduleRunSummary {
                scheduled_at,
                started_at: None,
                finished_at: (status != ScheduleRunStatus::Running).then(now_ms),
                data: ScheduleRunResult {
                    status,
                    notification: ScheduleNotificationResult::None,
                    delivered: None,
                    branch_id: None,
                    exit_code: None,
                    signal: None,
                    duration_ms: None,
                    error: None,
                    stdout_truncated: false,
                    stderr_truncated: false,
                },
            },
            stdout: String::new(),
            stderr: String::new(),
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

    pub async fn bot_schedule_runs(
        &self,
        bot: SessionId,
        id: Uuid,
        before: Option<i64>,
    ) -> Result<ScheduleRunPage> {
        self.ensure_open()?;
        self.store.bot_schedule_runs(bot, id, before).await
    }

    pub async fn bot_schedule_run(
        &self,
        bot: SessionId,
        id: Uuid,
        scheduled_at: i64,
    ) -> Result<ScheduleRun> {
        self.ensure_open()?;
        self.store.bot_schedule_run(bot, id, scheduled_at).await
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
        config: ScheduleConfig,
        revision: u64,
    ) -> Result<BotSchedule> {
        self.update_bot_schedule_with_confirmation(bot, id, config, revision, true)
            .await
    }

    /// For operator-facing adapters; an unconfirmed script may only be disabled unchanged.
    pub async fn update_bot_schedule_with_confirmation(
        &self,
        bot: SessionId,
        id: Uuid,
        mut config: ScheduleConfig,
        revision: u64,
        script_confirmed: bool,
    ) -> Result<BotSchedule> {
        self.ensure_open()?;
        let permit = self.write_budget(config.validate()?)?;
        self.store
            .update_bot_schedule(bot, id, config, revision, script_confirmed, permit)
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

struct ScheduleScan {
    through: i64,
    after: (i64, Uuid),
}

#[derive(Default)]
pub(crate) struct ScheduleRuns {
    jobs: JoinSet<ScheduleRun>,
    running: HashMap<Id, Running>,
    scan: Option<ScheduleScan>,
    pub(crate) bash: Option<PathBuf>,
}

impl ScheduleRuns {
    pub(crate) fn restart_scan(&mut self) {
        self.scan = None;
    }

    fn has_capacity(&self) -> bool {
        self.running.len() < MAX_RUNNING_SCRIPTS
    }

    fn start(
        &mut self,
        schedule: BotSchedule,
        scheduled_at: i64,
        directory: PathBuf,
        bash: PathBuf,
        cancel: CancellationToken,
    ) {
        let ScheduleAction::Script {
            script,
            timeout_seconds,
            ..
        } = &schedule.config.action
        else {
            return;
        };
        let job = self.jobs.spawn(script::run(
            scheduled_at,
            script.clone(),
            directory,
            bash,
            *timeout_seconds,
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

    pub(crate) fn has_running_for(&self, bot: SessionId) -> bool {
        self.running.values().any(|job| job.schedule.bot_id == bot)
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
    pub(crate) async fn tick_schedules(&mut self) -> Result<Option<tokio::time::Instant>> {
        let now = now_ms();
        // Bound a sweep in time so newly due work cannot keep it from wrapping.
        let through = self
            .bot_schedules
            .scan
            .as_ref()
            .map_or(now, |scan| scan.through.min(now));
        let after = self.bot_schedules.scan.as_ref().map(|scan| scan.after);
        let include_scripts =
            self.bot_schedules.bash.is_some() && self.bot_schedules.has_capacity();
        let route = &self.model.route;
        let schedules = self
            .store
            .due_bot_schedules(through, after, include_scripts)
            .await?;
        self.bot_schedules.scan =
            schedules
                .get(usize::from(SCAN_LIMIT) - 1)
                .map(|last| ScheduleScan {
                    through,
                    after: (last.next_at, last.id),
                });
        for schedule in schedules {
            match &schedule.config.action {
                ScheduleAction::Prompt { .. } => {
                    self.store
                        .queue_scheduled_prompt(schedule, now, route.clone())
                        .await?;
                }
                ScheduleAction::Script { .. } if self.bot_schedules.has_capacity() => {
                    let Some(bash) = self.bot_schedules.bash.clone() else {
                        continue;
                    };
                    let claim = self
                        .store
                        .claim_scheduled_script(schedule.clone(), now, route.clone())
                        .await?;
                    if let Some((scheduled_at, directory, cancel)) = claim {
                        self.bot_schedules
                            .start(schedule, scheduled_at, directory, bash, cancel);
                    }
                }
                ScheduleAction::Script { .. } => {}
            }
        }
        if self.bot_schedules.scan.is_some() {
            return Ok(Some(tokio::time::Instant::now()));
        }
        // A due row rejected at claim time waits for an admission change.
        // Do not keep waking on a stale or temporarily blocked occurrence.
        let scripts = self.bot_schedules.bash.is_some() && self.bot_schedules.has_capacity();
        let next = self.store.next_schedule(through, scripts).await?;
        Ok(next.map(|at| {
            tokio::time::Instant::now()
                + std::time::Duration::from_millis(at.saturating_sub(now_ms()).max(0) as u64)
        }))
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
            Ok((_, run)) => run,
            Err(_) => ScheduleRun::new(job.scheduled_at, ScheduleRunStatus::Interrupted),
        };
        let allow_notification = !job.cancel.is_cancelled();
        self.store
            .finish_scheduled_script(
                job.schedule,
                run,
                allow_notification,
                self.model.route.clone(),
            )
            .await
    }
}
