use super::{ScheduleRun, ScheduleRunStatus};
use ash_core::CancellationToken;
use std::{io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const OUTPUT_LIMIT: u64 = 16 * 1024;

pub(super) async fn run(
    scheduled_at: i64,
    script: String,
    directory: PathBuf,
    cancel: CancellationToken,
) -> ScheduleRun {
    let mut result = ScheduleRun::new(scheduled_at, ScheduleRunStatus::Failed);
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let outcome = async {
        let mut child = command.spawn()?;
        // Kill the group even if the shell exits first while a descendant holds a pipe open.
        #[cfg(unix)]
        let _group = ProcessGroup(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(rustix::process::Pid::from_raw),
        );
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout pipe"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing stderr pipe"))?;
        tokio::try_join!(child.wait(), capture(stdout), capture(stderr))
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => result.status = ScheduleRunStatus::Interrupted,
        response = tokio::time::timeout(TIMEOUT, outcome) => match response {
            Ok(Ok((exit, stdout, stderr))) => {
                result.stdout = stdout;
                result.stderr = stderr;
                if exit.success() {
                    result.status = ScheduleRunStatus::Succeeded;
                } else {
                    result.error = Some(format!("脚本退出：{exit}"));
                }
            }
            Ok(Err(error)) => result.error = Some(error.to_string()),
            Err(_) => result.error = Some("脚本超过 30 秒运行上限".into()),
        }
    }
    result.finished_at = super::now_ms();
    result
}

async fn capture(reader: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(io::Error::other("脚本的单路输出超过 16 KiB"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(unix)]
struct ProcessGroup(Option<rustix::process::Pid>);

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}
