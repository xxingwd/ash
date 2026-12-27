//! Code runs outside the model. Only a successful, still-current claim can
//! commit its state and notification alongside the run history.
use super::{now_ms, script, CodeClaim, ScheduleRun, ScheduleRunStatus};
use ash_code_mode::{run_scheduled, ExecCommandOutput, ScheduledInvoker};
use ash_core::{CancellationToken, ToolError};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) struct Completion {
    pub run: ScheduleRun,
    pub state: Option<String>,
    pub notification: String,
}

impl Completion {
    pub(super) fn interrupted(due: i64) -> Self {
        Self {
            run: ScheduleRun::new(due, ScheduleRunStatus::Interrupted),
            state: None,
            notification: String::new(),
        }
    }
}

struct Commands {
    directory: PathBuf,
    bash: PathBuf,
}

#[async_trait::async_trait]
impl ScheduledInvoker for Commands {
    async fn exec_command(
        &self,
        cmd: String,
        cancel: CancellationToken,
    ) -> Result<ExecCommandOutput, ToolError> {
        let result = script::run(
            now_ms(),
            cmd,
            self.directory.clone(),
            self.bash.clone(),
            None,
            cancel,
        )
        .await;
        let data = result.summary.data;
        if data.status == ScheduleRunStatus::Cancelled {
            return Err(ToolError::Cancelled);
        }
        if let Some(error) = data.error {
            return Err(ToolError::Execution(error));
        }
        if data.stdout_truncated || data.stderr_truncated {
            return Err(ToolError::Execution(
                "command output exceeded the capture limit".into(),
            ));
        }
        let exit_code = data.exit_code.ok_or_else(|| {
            ToolError::Execution(format!(
                "command exited without a status (signal {:?})",
                data.signal
            ))
        })?;
        Ok(ExecCommandOutput {
            output: result.stdout,
            stderr: result.stderr,
            exit_code,
        })
    }
}

pub(super) async fn run(
    claim: CodeClaim,
    code: String,
    bash: PathBuf,
    timeout_seconds: u32,
) -> Completion {
    let mut completion = Completion::interrupted(claim.due);
    let run = &mut completion.run;
    let started = Instant::now();
    run.summary.started_at = Some(now_ms());
    let commands = Commands {
        directory: claim.directory,
        bash,
    };
    let cancel = claim.cancel.child_token();
    let execution = run_scheduled(code, claim.state, cancel.clone(), &commands);
    tokio::pin!(execution);
    let outcome = tokio::select! {
        biased;
        () = tokio::time::sleep(Duration::from_secs(timeout_seconds.into())) => {
            cancel.cancel();
            let _ = execution.await;
            Err(ToolError::DeadlineExceeded)
        }
        result = &mut execution => result,
    };
    run.summary.data.status = match outcome {
        Ok(output) => {
            run.stdout = output.text;
            completion.notification = output.notification;
            completion.state = Some(output.state);
            ScheduleRunStatus::Succeeded
        }
        Err(ToolError::Cancelled) => ScheduleRunStatus::Cancelled,
        Err(ToolError::DeadlineExceeded) => ScheduleRunStatus::TimedOut,
        Err(error) => {
            let mut message = error.to_string();
            message.truncate(message.floor_char_boundary(8192));
            run.summary.data.error = Some(message);
            ScheduleRunStatus::Failed
        }
    };
    run.summary.finished_at = Some(now_ms());
    run.summary.data.duration_ms = Some(started.elapsed().as_millis() as u64);
    completion
}
