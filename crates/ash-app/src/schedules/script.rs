use super::{ScheduleRun, ScheduleRunStatus};
use ash_core::CancellationToken;
use std::{
    io,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const OUTPUT_LIMIT: usize = 16 * 1024;

pub(super) async fn run(
    scheduled_at: i64,
    script: String,
    directory: PathBuf,
    bash: PathBuf,
    timeout_seconds: Option<u32>,
    cancel: CancellationToken,
) -> ScheduleRun {
    let mut result = ScheduleRun::new(scheduled_at, ScheduleRunStatus::Failed);
    if cancel.is_cancelled() {
        result.summary.data.status = ScheduleRunStatus::Cancelled;
        result.summary.finished_at = Some(super::now_ms());
        return result;
    }

    let mut command = Command::new(bash);
    command
        .arg("-c")
        .arg(script)
        .current_dir(directory)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let start = Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            result.summary.data.error = Some(format!("failed to start script: {error}"));
            result.summary.finished_at = Some(super::now_ms());
            return result;
        }
    };
    result.summary.started_at = Some(super::now_ms());
    #[cfg(unix)]
    let mut group = ProcessGroup(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw),
    );
    // Both pipes are requested above; Tokio always supplies them after a successful spawn.
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        result.summary.data.error = Some("missing script output pipe".into());
        #[cfg(unix)]
        group.kill();
        let _ = child.kill().await;
        let _ = child.wait().await;
        result.summary.finished_at = Some(super::now_ms());
        result.summary.data.duration_ms =
            Some(start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        return result;
    };
    let mut stdout_capture = Capture::default();
    let mut stderr_capture = Capture::default();
    let mut exit = None;
    let status;
    {
        let stdout = stdout_capture.read(stdout);
        let stderr = stderr_capture.read(stderr);
        tokio::pin!(stdout, stderr);
        let mut out = None;
        let mut err = None;
        let deadline = async {
            match timeout_seconds {
                Some(seconds) => tokio::time::sleep(Duration::from_secs(u64::from(seconds))).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(deadline);
        status = loop {
            if exit.is_some() && out.is_some() && err.is_some() {
                break None;
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => break Some(ScheduleRunStatus::Cancelled),
                () = &mut deadline => break Some(ScheduleRunStatus::TimedOut),
                value = child.wait(), if exit.is_none() => {
                    match value {
                        Ok(value) => exit = Some(value),
                        Err(error) => { result.summary.data.error = Some(format!("failed to wait for script: {error}")); break Some(ScheduleRunStatus::Failed); }
                    }
                }
                value = &mut stdout, if out.is_none() => {
                    let failed = value.is_err();
                    out = Some(value);
                    if failed { break Some(ScheduleRunStatus::Failed); }
                }
                value = &mut stderr, if err.is_none() => {
                    let failed = value.is_err();
                    err = Some(value);
                    if failed { break Some(ScheduleRunStatus::Failed); }
                }
            }
        };
        #[cfg(unix)]
        group.kill();
        if exit.is_none() {
            #[cfg(not(unix))]
            let _ = child.start_kill();
            match child.wait().await {
                Ok(value) => exit = Some(value),
                Err(error) => {
                    result.summary.data.error = Some(format!("failed to reap script: {error}"))
                }
            }
        }
        // An escaped descendant can retain a pipe indefinitely. Drain buffered data
        // briefly, then drop the readers while keeping what they already captured.
        let drain = async {
            tokio::join!(
                async {
                    if out.is_none() {
                        out = Some(stdout.await);
                    }
                },
                async {
                    if err.is_none() {
                        err = Some(stderr.await);
                    }
                },
            );
        };
        let _ = tokio::time::timeout(Duration::from_millis(100), drain).await;
        for error in [out.as_ref(), err.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_ref().err())
        {
            result.summary.data.error = Some(format!("failed to read script output: {error}"));
        }
        if out.is_none() {
            result.summary.data.stdout_truncated = true;
        }
        if err.is_none() {
            result.summary.data.stderr_truncated = true;
        }
    }
    let (stdout, stdout_truncated) = stdout_capture.finish();
    let (stderr, stderr_truncated) = stderr_capture.finish();
    result.stdout = stdout;
    result.stderr = stderr;
    result.summary.data.stdout_truncated |= stdout_truncated;
    result.summary.data.stderr_truncated |= stderr_truncated;
    if let Some(exit) = exit {
        result.summary.data.exit_code = exit.code();
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            result.summary.data.signal = exit.signal();
        }
        result.summary.data.status = status.unwrap_or_else(|| {
            if exit.success() && result.summary.data.error.is_none() {
                ScheduleRunStatus::Succeeded
            } else {
                ScheduleRunStatus::Failed
            }
        });
    } else if let Some(status) = status {
        result.summary.data.status = status;
    }
    result.summary.finished_at = Some(super::now_ms());
    result.summary.data.duration_ms =
        Some(start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
    result
}

#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capture {
    async fn read(&mut self, mut reader: impl AsyncRead + Unpin) -> io::Result<()> {
        let mut buffer = [0; 8192];
        loop {
            let n = reader.read(&mut buffer).await?;
            if n == 0 {
                return Ok(());
            }
            let keep = n.min(OUTPUT_LIMIT - self.bytes.len());
            self.bytes.extend_from_slice(&buffer[..keep]);
            self.truncated |= keep < n;
        }
    }

    fn finish(self) -> (String, bool) {
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        let mut truncated = self.truncated;
        if text.len() > OUTPUT_LIMIT {
            let mut end = OUTPUT_LIMIT;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            truncated = true;
        }
        (text, truncated)
    }
}

#[cfg(unix)]
struct ProcessGroup(Option<rustix::process::Pid>);

#[cfg(unix)]
impl ProcessGroup {
    fn kill(&mut self) {
        if let Some(group) = self.0.take() {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    async fn execute(script: &str, timeout: Option<u32>, cancel: CancellationToken) -> ScheduleRun {
        let directory = tempfile::tempdir().unwrap();
        run(
            123,
            script.into(),
            directory.path().into(),
            "/bin/bash".into(),
            timeout,
            cancel,
        )
        .await
    }

    #[tokio::test]
    async fn runs_bash_and_reports_exit_status() {
        let bash = execute(
            "[[ x == x ]] && echo ok; echo warning >&2",
            Some(5),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(bash.summary.data.status, ScheduleRunStatus::Succeeded);
        assert_eq!(bash.summary.data.exit_code, Some(0));
        assert_eq!(bash.stdout, "ok\n");
        assert_eq!(bash.stderr, "warning\n");
        let failed = execute("exit 7", Some(5), CancellationToken::new()).await;
        assert_eq!(failed.summary.data.status, ScheduleRunStatus::Failed);
        assert_eq!(failed.summary.data.exit_code, Some(7));
    }

    #[tokio::test]
    async fn drains_and_bounds_each_stream_even_with_invalid_utf8() {
        let result = execute("head -c 50000 /dev/zero | tr '\\000' x; head -c 50000 /dev/zero | tr '\\000' y >&2; printf '\\377'", Some(5), CancellationToken::new()).await;
        assert_eq!(result.summary.data.status, ScheduleRunStatus::Succeeded);
        assert_eq!(result.stdout.len(), OUTPUT_LIMIT);
        assert_eq!(result.stderr.len(), OUTPUT_LIMIT);
        assert!(result.summary.data.stdout_truncated && result.summary.data.stderr_truncated);
        let invalid = execute(
            "head -c 16384 /dev/zero | tr '\\000' '\\377'",
            Some(5),
            CancellationToken::new(),
        )
        .await;
        assert!(invalid.stdout.len() <= OUTPUT_LIMIT);
        assert!(invalid.summary.data.stdout_truncated);
    }

    #[tokio::test]
    async fn starts_with_a_minimal_environment() {
        let result = execute("env", Some(5), CancellationToken::new()).await;
        assert_eq!(result.summary.data.status, ScheduleRunStatus::Succeeded);
        assert!(result.stdout.lines().any(|line| line.starts_with("PATH=")));
        assert!(!result
            .stdout
            .lines()
            .any(|line| line.starts_with("BASH_ENV=")));
        assert!(!result
            .stdout
            .lines()
            .any(|line| line.contains("TOKEN=") || line.contains("SECRET=")));
    }

    #[tokio::test]
    async fn timeout_preserves_output_and_kills_descendant_holding_pipes() {
        let result = execute(
            "printf before; printf error >&2; sleep 30 & wait",
            Some(1),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(result.summary.data.status, ScheduleRunStatus::TimedOut);
        assert_eq!(result.stdout, "before");
        assert_eq!(result.stderr, "error");
        assert!(result.summary.data.duration_ms.unwrap() < 5000);
    }

    #[tokio::test]
    async fn cancellation_without_timeout_preserves_output() {
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let task =
            tokio::spawn(
                async move { execute("printf before; sleep 30 & wait", None, cancel).await },
            );
        tokio::time::sleep(Duration::from_millis(200)).await;
        trigger.cancel();
        let result = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.summary.data.status, ScheduleRunStatus::Cancelled);
        assert_eq!(result.stdout, "before");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn escaped_session_cannot_hold_cancelled_runner_open() {
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("escaped.pid");
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let task = tokio::spawn(run(
            123,
            "setsid sh -c 'echo $$ > escaped.pid; sleep 15' & while [ ! -f escaped.pid ]; do sleep 0.01; done; printf before; printf error >&2; wait".into(),
            directory.path().into(),
            "/bin/bash".into(),
            None,
            cancel,
        ));
        let pid: i32 = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = tokio::fs::read_to_string(&pid_file).await {
                    if let Ok(pid) = text.trim().parse() {
                        break pid;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut escaped = ProcessGroup(rustix::process::Pid::from_raw(pid));
        tokio::time::sleep(Duration::from_millis(100)).await;
        trigger.cancel();
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        escaped.kill();
        assert_eq!(result.summary.data.status, ScheduleRunStatus::Cancelled);
        assert_eq!(result.stdout, "before");
        assert_eq!(result.stderr, "error");
        assert!(result.summary.data.stdout_truncated);
        assert!(result.summary.data.stderr_truncated);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn escaped_session_cannot_hold_timed_out_runner_open() {
        let directory = tempfile::tempdir().unwrap();
        let result = tokio::time::timeout(Duration::from_secs(4), run(
            123,
            "setsid sh -c 'echo $$ > escaped.pid; sleep 15' & while [ ! -f escaped.pid ]; do sleep 0.01; done; printf before; wait".into(),
            directory.path().into(), "/bin/bash".into(), Some(1), CancellationToken::new(),
        )).await.unwrap();
        let pid: i32 = std::fs::read_to_string(directory.path().join("escaped.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        ProcessGroup(rustix::process::Pid::from_raw(pid)).kill();
        assert_eq!(result.summary.data.status, ScheduleRunStatus::TimedOut);
        assert_eq!(result.stdout, "before");
        assert!(result.summary.data.stdout_truncated);
    }

    #[tokio::test]
    async fn reports_spawn_errors() {
        let directory = tempfile::tempdir().unwrap();
        let result = run(
            123,
            "true".into(),
            directory.path().into(),
            "/nonexistent/ash-test-bash".into(),
            Some(5),
            CancellationToken::new(),
        )
        .await;
        assert_eq!(result.summary.data.status, ScheduleRunStatus::Failed);
        assert!(result.summary.data.error.is_some());
        assert!(result.summary.started_at.is_none());
    }
}
