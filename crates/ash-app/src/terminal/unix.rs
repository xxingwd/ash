use super::{Command, Display, Live, Terminal, TerminalSize};
#[cfg(target_os = "linux")]
use crate::terminal_process::TerminalProcess;
use ash_core::{AshError, CancellationToken};
use portable_pty::{native_pty_system, MasterPty, PtySize};
#[cfg(not(target_os = "linux"))]
use portable_pty::{Child, CommandBuilder};
use rustix::io::Errno;
#[cfg(not(target_os = "linux"))]
use rustix::process::{kill_process_group, Pid, Signal};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::fd::BorrowedFd,
    path::Path,
    sync::{Arc, OnceLock},
};
use tokio::{
    io::{unix::AsyncFd, Interest},
    sync::mpsc,
};

impl From<TerminalSize> for PtySize {
    fn from(size: TerminalSize) -> Self {
        Self {
            cols: size.cols,
            rows: size.rows,
            ..Self::default()
        }
    }
}

pub(super) fn start(terminal: Terminal, directory: &Path, shell: &Path) -> Result<Live, AshError> {
    let size = TerminalSize { cols: 80, rows: 24 };
    let pair = native_pty_system()
        .openpty(size.into())
        .map_err(io::Error::other)?;
    let raw = pair
        .master
        .as_raw_fd()
        .ok_or_else(|| io::Error::other("PTY has no file descriptor"))?;
    // The master remains alive while its descriptor is borrowed and duplicated.
    let file = File::from(
        rustix::io::fcntl_dupfd_cloexec(unsafe { BorrowedFd::borrow_raw(raw) }, 0)
            .map_err(io::Error::from)?,
    );
    rustix::io::ioctl_fionbio(&file, true).map_err(io::Error::from)?;
    let io = AsyncFd::new(file)?;
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = tokio::process::Command::new(shell);
        command.current_dir(directory);
        command
    };
    #[cfg(not(target_os = "linux"))]
    let mut command = {
        let mut command = CommandBuilder::new(shell);
        command.cwd(directory);
        command
    };
    command.env_remove("TMUX");
    command.env_remove("NO_COLOR");
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    #[cfg(target_os = "linux")]
    let child = {
        use rustix::pty::{ioctl_tiocgptpeer, OpenptFlags};
        let slave = ioctl_tiocgptpeer(
            io.get_ref(),
            OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC,
        )
        .map_err(io::Error::from)?;
        command
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        TerminalProcess::spawn(command, true)?
    };
    #[cfg(not(target_os = "linux"))]
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(io::Error::other)?;
    drop(pair.slave);
    let (input, commands) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let closed = CancellationToken::new();
    let cleanup_error = Arc::new(OnceLock::new());
    tokio::spawn(run(
        Pty {
            master: pair.master,
            io,
            child,
        },
        Display::new(size),
        commands,
        cancel.clone(),
        closed.clone(),
        cleanup_error.clone(),
    ));
    Ok(Live {
        terminal,
        input,
        cancel,
        closed,
        cleanup_error,
    })
}

struct Pty {
    master: Box<dyn MasterPty + Send>,
    io: AsyncFd<File>,
    #[cfg(target_os = "linux")]
    child: TerminalProcess,
    #[cfg(not(target_os = "linux"))]
    child: Box<dyn Child + Send + Sync>,
}
impl Pty {
    #[cfg(target_os = "linux")]
    fn terminate(&mut self) {
        self.child.stop();
    }

    #[cfg(not(target_os = "linux"))]
    fn terminate(&mut self) {
        // The foreground job may have a different group from the shell.
        let foreground = self.master.process_group_leader().and_then(Pid::from_raw);
        let shell = self
            .child
            .process_id()
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(Pid::from_raw);
        if let Some(group) = foreground.filter(|group| Some(*group) != shell) {
            let _ = kill_process_group(group, Signal::KILL);
        }
        if let Some(group) = shell {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

async fn run(
    mut pty: Pty,
    mut display: Display,
    mut commands: mpsc::Receiver<Command>,
    cancel: CancellationToken,
    closed: CancellationToken,
    cleanup_error: Arc<OnceLock<String>>,
) {
    let result = drive(&mut pty, &mut display, &mut commands, cancel).await;
    if !matches!(result, Ok(Exit::Reaped)) {
        pty.terminate();
    }
    let Pty {
        master,
        io,
        mut child,
    } = pty;
    // Closing the master also hangs up the controlling terminal. Do not use the
    // portable-pty writer wrapper: dropping it injects a newline and Ctrl+D.
    drop((master, io));
    #[cfg(target_os = "linux")]
    let cleanup = child.wait().await;
    #[cfg(not(target_os = "linux"))]
    let cleanup = tokio::task::spawn_blocking(move || child.wait())
        .await
        .map_err(io::Error::other)
        .and_then(|status| status.map(|_| ()));
    if let Err(error) = cleanup {
        tracing::warn!(%error, "cannot reap project terminal processes");
        let _ = cleanup_error.set(error.to_string());
    }
    if let Err(error) = result {
        tracing::debug!(%error, "project terminal ended");
    }
    drop(display);
    closed.cancel();
}

enum Exit {
    Stop,
    Reaped,
}

async fn drive(
    pty: &mut Pty,
    display: &mut Display,
    commands: &mut mpsc::Receiver<Command>,
    cancel: CancellationToken,
) -> io::Result<Exit> {
    #[cfg(target_os = "linux")]
    let wait = pty.child.wait();
    #[cfg(not(target_os = "linux"))]
    let wait = async {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(150));
        loop {
            tick.tick().await;
            if pty.child.try_wait()?.is_some() {
                return Ok::<_, io::Error>(());
            }
        }
    };
    tokio::pin!(wait);
    let mut buffer = [0; 8192];
    let mut pending = VecDeque::<u8>::new();
    loop {
        let next = pending.as_slices().0;
        tokio::select! {
            _ = cancel.cancelled() => return Ok(Exit::Stop),
            result = pty.io.async_io(Interest::READABLE, |mut file| file.read(&mut buffer)) => {
                let count = match result {
                    Ok(0) => return Ok(Exit::Stop),
                    Ok(count) => count,
                    Err(error) if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => return Ok(Exit::Stop),
                    Err(error) => return Err(error),
                };
                for answer in display.screen.advance(&buffer[..count]) {
                    // A program emitting queries without reading must not grow the queue.
                    if pending.len() + answer.len() <= 128 * 1024 {
                        pending.extend(answer);
                    }
                }
                display.publish();
            }
            result = pty.io.async_io(Interest::WRITABLE, |mut file| file.write(next)), if !next.is_empty() => {
                let count = result?;
                if count == 0 {
                    return Err(io::Error::from(io::ErrorKind::WriteZero));
                }
                pending.drain(..count);
            }
            command = commands.recv(), if next.is_empty() => {
                match command {
                    Some(Command::Input(bytes)) => pending.extend(bytes),
                    Some(Command::Resize(view, size)) if view == display.current_view => {
                        display.resize(size, || pty.master.resize(size.into()).map_err(io::Error::other))?;
                    }
                    Some(Command::Resize(..)) => {},
                    Some(Command::Attach(size, reply)) => {
                        display.resize(size, || pty.master.resize(size.into()).map_err(io::Error::other))?;
                        display.attach(reply);
                    }
                    None => return Ok(Exit::Stop),
                }
            }
            result = &mut wait => {
                result?;
                // Collect the last readable output without blocking on the slave.
                let mut file = pty.io.get_ref();
                if let Ok(count) = file.read(&mut buffer) {
                    if count != 0 {
                        display.screen.advance(&buffer[..count]);
                        display.publish();
                    }
                }
                return Ok(Exit::Reaped);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TerminalAttachment;
    use ash_core::{ProjectId, TerminalId};
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::time::timeout;

    #[tokio::test]
    async fn project_terminal_reaps_detached_jobs_on_stop_and_shell_exit() {
        use crate::terminal_process::tests::{detached_pids, DETACH};
        for stop in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let live = start(
                Terminal {
                    project_id: ProjectId::new(),
                    id: TerminalId::new(),
                    title: "fixture".into(),
                },
                temp.path(),
                Path::new("/bin/sh"),
            )
            .unwrap();
            let _close_on_failure = live.cancel.clone().drop_guard();
            live.input
                .send(Command::Input(DETACH.as_bytes().to_vec()))
                .await
                .unwrap();
            let pids = detached_pids(temp.path()).await;
            if stop {
                live.cancel.cancel();
            } else {
                live.input
                    .send(Command::Input(b"exit\n".to_vec()))
                    .await
                    .unwrap();
            }
            timeout(Duration::from_secs(3), live.closed.cancelled())
                .await
                .unwrap();
            for pid in pids {
                assert!(
                    !Path::new(&format!("/proc/{pid}")).exists(),
                    "process {pid} survived"
                );
            }
        }
    }

    #[tokio::test]
    async fn stop_does_not_wait_for_a_process_to_read_stalled_input() {
        let temp = tempfile::tempdir().unwrap();
        let shell = temp.path().join("fixture-shell");
        std::fs::write(
            &shell,
            "#!/bin/sh\n/bin/stty -echo -icanon\nprintf 'READY\\n'\nexec /bin/sleep 60\n",
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
        let live = Arc::new(
            start(
                Terminal {
                    project_id: ProjectId::new(),
                    id: TerminalId::new(),
                    title: "fixture".into(),
                },
                temp.path(),
                &shell,
            )
            .unwrap(),
        );
        let _close_on_failure = live.cancel.clone().drop_guard();
        let deadline = Duration::from_secs(5);
        let mut feed = timeout(
            deadline,
            TerminalAttachment {
                state: live.clone(),
            }
            .subscribe(TerminalSize { cols: 80, rows: 24 }),
        )
        .await
        .unwrap()
        .unwrap();
        timeout(deadline, async {
            let mut bytes = feed.snapshot.bytes.to_vec();
            while !bytes.windows(5).any(|window| window == b"READY") {
                bytes.extend_from_slice(&feed.updates.recv().await.unwrap().bytes);
            }
        })
        .await
        .expect("fixture must start and stop reading the PTY");

        // No consumer can absorb this input; the actor must eventually stop
        // draining the bounded command channel without blocking cancellation.
        let blocked = async {
            for _ in 0..64 {
                feed.write(vec![b'x'; 65536]).await.unwrap();
            }
        };
        assert!(timeout(Duration::from_millis(200), blocked).await.is_err());
        live.cancel.cancel();
        timeout(deadline, live.closed.cancelled())
            .await
            .expect("cancellation must close and reap the PTY even during a stalled write");
        assert!(feed.write(vec![b'x']).await.is_err());
    }
}
