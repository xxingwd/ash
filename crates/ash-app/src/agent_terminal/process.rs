use super::{logs, ExecArgs, Input, Registration, Session, Status, ToolError};
use crate::terminal_process::TerminalProcess;
use alacritty_terminal::vte::Parser;
use rustix::{
    pty::{grantpt, ioctl_tiocgptpeer, openpt, unlockpt, OpenptFlags},
    termios::{tcsetwinsize, Winsize},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{unix::AsyncFd, AsyncReadExt, AsyncWriteExt, Interest},
    net::unix::pipe,
    process::Command,
    sync::mpsc,
};

type Master = Arc<AsyncFd<File>>;

enum Stream {
    Pipe(pipe::Receiver),
    Pty(Master),
}

impl Stream {
    fn configure(command: &mut Command, tty: bool) -> io::Result<Self> {
        if !tty {
            // One kernel pipe preserves write order across both descriptors.
            let (tx, rx) = pipe::pipe()?;
            let out = tx.into_blocking_fd()?;
            command
                .stdin(Stdio::null())
                .stdout(out.try_clone()?)
                .stderr(out);
            return Ok(Self::Pipe(rx));
        }
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let master = File::from(openpt(flags)?);
        grantpt(&master)?;
        unlockpt(&master)?;
        let slave = ioctl_tiocgptpeer(&master, flags)?;
        tcsetwinsize(
            &master,
            Winsize {
                ws_row: 24,
                ws_col: 120,
                ws_xpixel: 0,
                ws_ypixel: 0,
            },
        )?;
        rustix::io::ioctl_fionbio(&master, true)?;
        command
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave);
        Ok(Self::Pty(Arc::new(AsyncFd::new(master)?)))
    }

    async fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Pipe(rx) => rx.read(buf).await,
            Self::Pty(master) => match master
                .async_io(Interest::READABLE, |mut file| file.read(buf))
                .await
            {
                Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(0),
                result => result,
            },
        }
    }

    async fn pump(mut self, session: &Session, mut log: tokio::fs::File) -> io::Result<()> {
        let mut parser = Parser::new();
        let mut transcript = logs::Transcript::default();
        let mut buf = vec![0; 32768];
        let mut carry = 0;
        loop {
            let n = self.read(&mut buf[carry..]).await?;
            if n == 0 {
                session.output.lock().append(&buf[..carry]);
                return Ok(());
            }
            let bytes = match self {
                Self::Pipe(_) => &buf[..carry + n],
                Self::Pty(_) => {
                    transcript.text.clear();
                    parser.advance(&mut transcript, &buf[..n]);
                    transcript.text.as_bytes()
                }
            };
            log.write_all(&bytes[carry..]).await?;
            log.flush().await?;
            // A yield between reads must not turn half a codepoint into U+FFFD.
            let end = complete_prefix(bytes);
            session.output.lock().append(&bytes[..end]);
            carry = bytes.len() - end;
            if carry > 0 {
                buf.copy_within(end..end + carry, 0);
            }
        }
    }
}

fn complete_prefix(bytes: &[u8]) -> usize {
    let tail = &bytes[bytes.len().saturating_sub(3)..];
    if let Some(start) = tail.iter().rposition(|byte| byte & 0xc0 != 0x80) {
        if let Err(e) = std::str::from_utf8(&tail[start..]) {
            if e.error_len().is_none() {
                return bytes.len() - tail.len() + start;
            }
        }
    }
    bytes.len()
}

pub(super) async fn launch(
    mut registration: Registration,
    shell: &Path,
    cwd: &Path,
    args: &ExecArgs,
) -> Result<(), ToolError> {
    let session = &registration.session;
    let log = logs::create(&session.output_path)
        .await
        .map_err(|e| ToolError::Execution(format!("cannot create command log: {e}")))?;
    let mut command = Command::new(shell);
    command
        .arg(if args.login { "-lc" } else { "-c" })
        .arg(&args.cmd)
        .current_dir(cwd)
        .env_remove("BASH_ENV")
        .env_remove("TMUX")
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("COLORTERM", "")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("GH_PAGER", "cat");
    let stream = Stream::configure(&mut command, args.tty)
        .map_err(|e| ToolError::Execution(format!("cannot open command streams: {e}")))?;
    let master = match &stream {
        Stream::Pty(fd) => Some(fd.clone()),
        Stream::Pipe(_) => None,
    };
    let input = registration
        .receiver
        .take()
        .ok_or_else(super::stdin_closed)?;
    if session.stop.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    let mut process = TerminalProcess::spawn(command, args.tty)
        .map_err(|e| ToolError::Execution(format!("cannot start command: {e}")))?;
    let _ = session.pid.set(process.shell_pid);
    let timeout = args.timeout_ms.map(|ms| Duration::from_millis(ms.get()));
    tokio::spawn(async move {
        let session = &registration.session;
        let pump = stream.pump(session, log);
        tokio::pin!(pump);
        let mut eof = false;
        let limit = async {
            match timeout {
                Some(duration) => tokio::time::sleep(duration).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(limit);
        let result = {
            let run = drive(&mut process, master, input);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    result = &mut run => break result.map(Some),
                    () = session.stop.cancelled() => break Ok(None),
                    () = session.close.cancelled() => break Ok(None),
                    () = &mut limit => break Ok(Some(Status::TimedOut)),
                    result = &mut pump, if !eof => {
                        eof = true;
                        if let Err(error) = result { break Err(error); }
                    }
                }
            }
        };
        let result = async {
            if !matches!(
                result,
                Ok(Some(Status::Exited { .. } | Status::Signaled { .. }))
            ) {
                process.stop();
                process.wait().await?;
            }
            if !eof {
                tokio::time::timeout(Duration::from_secs(1), pump)
                    .await
                    .map_err(|_| io::Error::other("command output did not reach EOF"))??;
            }
            Ok::<_, io::Error>(result?.unwrap_or(Status::Cancelled))
        }
        .await;
        let _ = session
            .outcome
            .set(result.map_err(|e| format!("command supervision failed: {e}")));
    });
    Ok(())
}

async fn drive(
    process: &mut TerminalProcess,
    master: Option<Master>,
    mut input: mpsc::Receiver<Input>,
) -> io::Result<Status> {
    loop {
        tokio::select! {
            result = process.wait() => {
                result?;
                let status = process.command_status()?;
                if let Some(exit_code) = status.code() { return Ok(Status::Exited { exit_code }); }
                let signal = status.signal().ok_or_else(|| io::Error::other("missing command status"))?;
                return Ok(Status::Signaled { signal });
            },
            Some(item) = input.recv() => {
                if item.receipt.is_closed() { continue; }
                let result = match &master {
                    Some(fd) => tokio::time::timeout(Duration::from_secs(5), write(fd, item.chars.as_bytes())).await
                        .unwrap_or_else(|_| Err(io::Error::other("PTY input timed out; delivery may be partial"))),
                    None if item.chars == "\x03" => process.interrupt(),
                    None => Err(io::Error::other("stdin is closed in pipe mode; start with tty=true for input")),
                };
                let _ = item.receipt.send(result);
            }
        }
    }
}

async fn write(master: &Master, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        let n = master
            .async_io(Interest::WRITABLE, |mut file| file.write(bytes))
            .await?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
    }
    Ok(())
}
