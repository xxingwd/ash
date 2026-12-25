//! One Linux subreaper per terminal. A job can change process groups or start
//! a new session, but its orphaned descendants still come back to this parent.
use rustix::{
    fs::{open, Mode, OFlags},
    io::{pread, Errno},
    process::{kill_process, set_child_subreaper, setsid, wait, waitpid, Pid, Signal, WaitOptions},
    runtime::{exit_group, kernel_fork, Fork},
};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::ExitStatusExt},
    },
};
use tokio::process::{Child, Command};

pub(crate) struct TerminalProcess {
    control: UnixStream,
    supervisor: Child,
    pub shell_pid: u32,
}

impl TerminalProcess {
    pub fn spawn(mut command: Command, pty: bool) -> io::Result<Self> {
        let (mut control, monitor) = UnixStream::pair()?;
        // SAFETY: only the shell branch returns to exec. Between fork and
        // exec/_exit use only stack storage and async-signal-safe operations.
        unsafe {
            command
                .process_group(0)
                .pre_exec(move || supervise(&monitor, pty));
        }
        let supervisor = command.spawn()?;
        drop(command);
        let mut pid = [0; 4];
        control.read_exact(&mut pid)?;
        Ok(Self {
            control,
            supervisor,
            shell_pid: u32::from_ne_bytes(pid),
        })
    }

    // The supervisor still owns the unreaped PID when it delivers SIGINT.
    pub fn interrupt(&self) -> io::Result<()> {
        (&self.control).write_all(&[3])
    }

    // Read once, after wait(). The supervisor's own exit status only describes cleanup.
    pub fn command_status(&self) -> io::Result<std::process::ExitStatus> {
        let mut status = [0; 4];
        (&self.control).read_exact(&mut status)?;
        Ok(std::process::ExitStatus::from_raw(i32::from_ne_bytes(
            status,
        )))
    }

    pub async fn wait(&mut self) -> io::Result<()> {
        let status = self.supervisor.wait().await?;
        match status.code() {
            Some(0) => Ok(()),
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => Err(io::Error::other(format!(
                "terminal supervisor exited with {status}"
            ))),
        }
    }

    pub fn stop(&self) {
        // EOF also covers an aborted Tokio task or a dead Ash parent.
        let _ = self.control.shutdown(Shutdown::Write);
    }
}

fn supervise(control: &UnixStream, pty: bool) -> io::Result<()> {
    set_child_subreaper(Some(Pid::INIT))?;
    let children = open(
        c"/proc/thread-self/children",
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    // SAFETY: the signal mask and descriptors belong to the newly forked
    // process. Block SIGCHLD before the shell can exit, even on exec failure.
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigfillset(&mut mask);
        if libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut()) < 0 {
            return Err(io::Error::last_os_error());
        }
        for signal in [
            libc::SIGCHLD,
            libc::SIGHUP,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTERM,
            libc::SIGALRM,
        ] {
            libc::signal(signal, libc::SIG_DFL);
        }
        libc::sigemptyset(&mut mask);
        libc::sigaddset(&mut mask, libc::SIGCHLD);
        let events = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC);
        if events < 0
            || libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) < 0
        {
            return Err(io::Error::last_os_error());
        }
        match kernel_fork()? {
            Fork::Child(_) => {
                setsid()?;
                if pty && libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::sigemptyset(&mut mask);
                if libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut()) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            }
            Fork::ParentOf(shell) => {
                // Release all inherited descriptors including the spawn error
                // pipe, terminal streams and other terminals' control sockets.
                let ready = libc::dup2(control.as_raw_fd(), 0) == 0
                    && libc::dup2(events, 1) == 1
                    && libc::dup2(children.as_raw_fd(), 2) == 2
                    && libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) == 0;
                if ready {
                    let bytes = shell.as_raw_pid().to_ne_bytes();
                    if libc::write(0, bytes.as_ptr().cast(), bytes.len()) == 4 {
                        if let Some(status) = watch(shell) {
                            let bytes = status.to_ne_bytes();
                            // The owner may already have dropped its endpoint.
                            libc::write(0, bytes.as_ptr().cast(), bytes.len());
                        }
                    }
                }
                let result = reap_tree(if ready { 2 } else { children.as_raw_fd() });
                exit_group(result.err().map_or(0, Errno::raw_os_error))
            }
        }
    }
}

// Include children created with a nonstandard clone exit signal.
const ALL: WaitOptions = WaitOptions::from_bits_retain(libc::__WALL as u32);

fn watch(shell: Pid) -> Option<i32> {
    let mut fds = [0, 1].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let mut event = [0_u8; std::mem::size_of::<libc::signalfd_siginfo>()];
    loop {
        // SAFETY: these two descriptors and buffers are private to this
        // single-threaded monitor.
        unsafe {
            if libc::poll(fds.as_mut_ptr(), 2, -1) < 0 {
                return None;
            }
            if fds[0].revents != 0 {
                let mut byte = 0u8;
                if libc::read(0, (&mut byte as *mut u8).cast(), 1) != 1 || byte != 3 {
                    return None;
                }
                libc::kill(-shell.as_raw_pid(), libc::SIGINT);
            }
            if fds[1].revents == 0 {
                continue;
            }
            if libc::read(1, event.as_mut_ptr().cast(), event.len()) <= 0 {
                return None;
            }
        }
        while let Ok(Some((pid, status))) = wait(ALL | WaitOptions::NOHANG) {
            if pid == shell {
                return Some(status.as_raw());
            }
        }
    }
}

fn reap_tree(fd: i32) -> rustix::io::Result<()> {
    // Only this process can reap its direct children, so their PIDs stay
    // reserved until waitpid. Re-read after each adoption, including double forks.
    let mut buf = [0u8; 32];
    // SAFETY: the monitor keeps this proc descriptor open until _exit.
    let children = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    loop {
        let count = pread(children, &mut buf, 0)?;
        if count == 0 {
            return Ok(());
        }
        let digits = buf[..count].split(|b| *b == b' ').next().ok_or(Errno::IO)?;
        let pid = std::str::from_utf8(digits)
            .ok()
            .and_then(|s| s.parse().ok())
            .and_then(Pid::from_raw)
            .ok_or(Errno::IO)?;
        // Verify the PID belongs to us before signalling it, even when
        // procfs was mounted from a different PID namespace.
        if waitpid(Some(pid), ALL | WaitOptions::NOHANG)?.is_none() {
            kill_process(pid, Signal::KILL)?;
            waitpid(Some(pid), ALL)?;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{path::Path, time::Duration};

    // The intermediate process exits, leaving a new session with no terminal
    // descriptors. Its child also inherits ignored HUP and TERM.
    pub(crate) const DETACH: &str = r#"setsid -f /bin/sh -c 'trap "" HUP TERM; sleep 30 & echo $$ $! > detached.pids; wait' </dev/null >/dev/null 2>&1
"#;

    pub(crate) async fn detached_pids(directory: &Path) -> [u32; 2] {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(directory.join("detached.pids")) {
                    if text.ends_with('\n') {
                        let ids: Vec<u32> = text
                            .split_whitespace()
                            .map(|s| s.parse().unwrap())
                            .collect();
                        return ids.try_into().unwrap();
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("detached process tree did not start")
    }

    #[tokio::test]
    async fn losing_the_control_socket_reaps_the_shell_and_detached_jobs() {
        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(temp.path())
            .arg("-c")
            .arg(format!("{DETACH}exec sleep 30"));
        let TerminalProcess {
            control,
            mut supervisor,
            shell_pid,
        } = TerminalProcess::spawn(command, false).unwrap();
        let [parent, child] = detached_pids(temp.path()).await;
        drop(control);
        let status = tokio::time::timeout(Duration::from_secs(3), supervisor.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        for pid in [shell_pid, parent, child] {
            assert!(
                !Path::new(&format!("/proc/{pid}")).exists(),
                "process {pid} survived"
            );
        }
    }

    #[tokio::test]
    async fn shell_exec_failure_is_reported_to_the_caller() {
        let result = TerminalProcess::spawn(Command::new("/dev/null/missing-shell"), false);
        assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::ENOTDIR));
    }
}
