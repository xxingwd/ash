use super::{not_live, Registration, Submission};
use crate::terminal_process::TerminalProcess;
use ash_core::ToolError;
use std::{path::Path, process::Stdio};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStdin, Command},
    sync::mpsc,
};

pub(super) fn launch(mut registration: Registration, directory: &Path) -> Result<(), ToolError> {
    if registration.session.stop.is_cancelled() {
        return Err(not_live());
    }
    let input = registration.receiver.take().ok_or_else(not_live)?;
    let (stdout, stderr) =
        registration.session.logs.create().map_err(|error| {
            ToolError::Execution(format!("cannot create terminal logs: {error}"))
        })?;
    let mut command = Command::new(&*registration.session.launch_shell);
    command
        .env_remove("BASH_ENV")
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(stderr);
    let mut process = TerminalProcess::spawn(command, false)
        .map_err(|error| ToolError::Execution(format!("cannot start terminal shell: {error}")))?;
    let stdin = process
        .take_stdin()
        .ok_or_else(|| ToolError::Execution("terminal stdin missing".into()))?;
    {
        let mut published = registration.session.pid.lock();
        if !registration.session.stop.is_cancelled() {
            *published = Some(process.shell_pid);
        }
    }
    tokio::spawn(async move {
        let session = &registration.session;
        let status = tokio::select! {
            biased;
            () = session.stop.cancelled() => None,
            result = process.wait() => Some(result),
            () = write_input(stdin, input) => None,
        };
        session.request_close(false);
        let result = match status {
            Some(result) => result,
            None => {
                process.stop();
                process.wait().await
            }
        };
        if let Err(error) = result {
            tracing::warn!(%error, "cannot reap private terminal processes");
            let _ = session.cleanup_error.set(error);
        }
    });
    Ok(())
}

async fn write_input(mut stdin: ChildStdin, mut input: mpsc::Receiver<Submission>) {
    while let Some(item) = input.recv().await {
        if item.written.is_closed() || item.cancellation.is_cancelled() {
            continue;
        }
        // Once a write starts, finish that line unless the entire session closes.
        // Dropping just the caller mid-write must not interleave a second line.
        let result = stdin.write_all(item.line.as_bytes()).await;
        let failed = result.is_err();
        let _ = item.written.send(result);
        if failed {
            break;
        }
    }
}
