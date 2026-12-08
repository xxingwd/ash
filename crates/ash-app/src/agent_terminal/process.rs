use super::{not_live, Registration, Submission};
use ash_core::ToolError;
use rustix::process::{kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, Command},
    sync::mpsc,
};

const EXIT_POLL: Duration = Duration::from_millis(25);

pub(super) fn launch(mut registration: Registration, directory: &Path) -> Result<(), ToolError> {
    if registration.session.stop.is_cancelled() {
        return Err(not_live());
    }
    let input = registration.receiver.take().ok_or_else(not_live)?;
    let (stdout, stderr) =
        registration.session.logs.create().map_err(|error| {
            ToolError::Execution(format!("cannot create terminal logs: {error}"))
        })?;
    let child = Command::new(&*registration.session.launch_shell)
        .env_remove("BASH_ENV")
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(stderr)
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| ToolError::Execution(format!("cannot start terminal shell: {error}")))?;
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
        .ok_or_else(|| ToolError::Execution("cannot identify terminal process group".into()))?;
    // A scope can close during spawn; even then the supervisor owns and reaps the child.
    {
        let mut published = registration.session.pid.lock();
        if !registration.session.stop.is_cancelled() {
            *published = Some(group.as_raw_nonzero().get().unsigned_abs());
        }
    }
    tokio::spawn(
        ManagedChild {
            group: ProcessGroup(Some(group)),
            child,
            registration,
        }
        .run(input),
    );
    Ok(())
}

// The unreaped leader reserves the numeric group ID while we signal it.
// The guard also handles a dropped supervisor (e.g. Tokio runtime teardown).
struct ProcessGroup(Option<Pid>);

impl ProcessGroup {
    fn kill(&mut self) {
        if let Some(group) = self.0.take() {
            if let Err(error) = kill_process_group(group, Signal::KILL) {
                if error != rustix::io::Errno::SRCH {
                    tracing::warn!(%group, %error, "cannot kill private terminal group");
                }
            }
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

// Drop order keeps both the unreaped child and registration alive while signaling the group.
struct ManagedChild {
    group: ProcessGroup,
    child: Child,
    registration: Registration,
}

impl ManagedChild {
    async fn run(mut self, input: mpsc::Receiver<Submission>) {
        let session = &self.registration.session;
        let child = &mut self.child;
        let group = &mut self.group;
        if let (Some(stdin), Some(pid)) = (child.stdin.take(), group.0) {
            tokio::select! {
                biased;
                () = session.stop.cancelled() => {},
                result = observe_exit(pid) => {
                    if let Err(error) = result {
                        tracing::warn!(%pid, %error, "cannot observe private terminal child");
                    }
                },
                () = write_input(stdin, input) => {},
            }
        }
        session.request_close(false);
        group.kill();
        if let Err(error) = child.wait().await {
            tracing::warn!(%error, "cannot reap private terminal child");
        }
    }
}

async fn observe_exit(pid: Pid) -> rustix::io::Result<()> {
    let mut poll = tokio::time::interval(EXIT_POLL);
    loop {
        poll.tick().await;
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
        ) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error),
        }
    }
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
