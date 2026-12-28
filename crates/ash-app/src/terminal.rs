//! Live project PTYs belong to the App, not a WebSocket connection.
mod screen;
#[cfg(unix)]
mod unix;

use crate::{App, Project};
use ash_core::{AppError, AshError, CancellationToken, ProjectId, TerminalId};
use parking_lot::Mutex;
use screen::Screen;
use serde::Serialize;
use std::{collections::HashMap, io, sync::Arc};
use tokio::sync::{broadcast, mpsc, oneshot};

#[cfg(unix)]
const PER_PROJECT: usize = 8;
#[cfg(unix)]
const PER_HOST: usize = 32;

#[derive(Debug, Clone, Serialize)]
pub struct Terminal {
    pub id: TerminalId,
    pub project_id: ProjectId,
    pub title: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}
impl TerminalSize {
    pub fn new(cols: u16, rows: u16) -> Option<Self> {
        ((2..=500).contains(&cols) && (1..=200).contains(&rows)).then_some(Self { cols, rows })
    }
}

#[derive(Clone)]
pub struct TerminalFrame {
    pub size: TerminalSize,
    pub bytes: Arc<[u8]>,
}

pub struct TerminalFeed {
    pub snapshot: TerminalFrame,
    pub updates: broadcast::Receiver<TerminalFrame>,
    attachment: TerminalAttachment,
    view_id: u64,
}
impl TerminalFeed {
    pub async fn write(&self, bytes: Vec<u8>) -> Result<(), AshError> {
        self.attachment.send(Command::Input(bytes)).await
    }
    pub async fn resize(&self, size: TerminalSize) -> Result<(), AshError> {
        self.attachment
            .send(Command::Resize(self.view_id, size))
            .await
    }
}

#[derive(Clone)]
pub struct TerminalAttachment {
    state: Arc<Live>,
}
impl TerminalAttachment {
    async fn send(&self, command: Command) -> Result<(), AshError> {
        self.state
            .input
            .send(command)
            .await
            .map_err(|_| AppError::NotFound.into())
    }
    pub async fn subscribe(self, size: TerminalSize) -> Result<TerminalFeed, AshError> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Attach(size, tx)).await?;
        let (snapshot, updates, view_id) = rx.await.map_err(|_| AppError::NotFound)?;
        Ok(TerminalFeed {
            snapshot,
            updates,
            view_id,
            attachment: self,
        })
    }
}

type Subscription = (TerminalFrame, broadcast::Receiver<TerminalFrame>, u64);
enum Command {
    Attach(TerminalSize, oneshot::Sender<Subscription>),
    Resize(u64, TerminalSize),
    Input(Vec<u8>),
}
struct Live {
    terminal: Terminal,
    input: mpsc::Sender<Command>,
    cancel: CancellationToken,
    closed: CancellationToken,
    cleanup_error: Arc<std::sync::OnceLock<String>>,
}

struct Display {
    screen: Screen,
    size: TerminalSize,
    current_view: u64,
    updates: broadcast::Sender<TerminalFrame>,
}
impl Display {
    fn new(size: TerminalSize) -> Self {
        Self {
            screen: Screen::new(size.cols, size.rows),
            size,
            current_view: 0,
            updates: broadcast::channel(64).0,
        }
    }
    fn publish(&mut self) {
        let bytes = self.screen.update();
        if !bytes.is_empty() {
            let _ = self.updates.send(TerminalFrame {
                size: self.size,
                bytes: bytes.into(),
            });
        }
    }
    fn resize(
        &mut self,
        size: TerminalSize,
        resize: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if self.size != size {
            resize()?;
            self.size = size;
            self.screen.resize(size.cols, size.rows);
            self.publish();
        }
        Ok(())
    }
    fn attach(&mut self, reply: oneshot::Sender<Subscription>) {
        let id = self.current_view + 1;
        let frame = TerminalFrame {
            size: self.size,
            bytes: self.screen.snapshot().into(),
        };
        if reply.send((frame, self.updates.subscribe(), id)).is_ok() {
            self.current_view = id;
        }
    }
}

#[derive(Default)]
pub(crate) struct Terminals {
    registry: Mutex<Registry>,
}
#[derive(Default)]
struct Registry {
    stopping: bool,
    sessions: HashMap<(ProjectId, TerminalId), Arc<Live>>,
}
impl Registry {
    fn retain_live(&mut self) {
        self.sessions
            .retain(|_, session| !session.closed.is_cancelled());
    }
}
impl Terminals {
    #[cfg(unix)]
    fn create(
        &self,
        project: Project,
        id: TerminalId,
        shell: &std::path::Path,
    ) -> Result<Terminal, AshError> {
        let mut registry = self.registry.lock();
        if registry.stopping {
            return Err(AppError::StorageUnavailable.into());
        }
        registry.retain_live();
        let key = (project.id, id);
        if let Some(existing) = registry.sessions.get(&key) {
            if existing.cancel.is_cancelled() {
                return Err(AppError::Busy.into());
            }
            return Ok(existing.terminal.clone());
        }
        let project_terminals = registry
            .sessions
            .values()
            .filter(|s| s.terminal.project_id == project.id);
        if registry.sessions.len() >= PER_HOST || project_terminals.clone().count() >= PER_PROJECT {
            return Err(AppError::Busy.into());
        }
        let number = project_terminals
            .filter_map(|s| s.terminal.title.strip_prefix("终端 ")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let terminal = Terminal {
            id,
            project_id: project.id,
            title: format!("终端 {number}"),
        };
        let live = unix::start(terminal.clone(), &project.directory, shell)?;
        registry.sessions.insert(key, Arc::new(live));
        Ok(terminal)
    }
    pub(crate) async fn shutdown(&self) {
        let sessions = {
            let mut registry = self.registry.lock();
            registry.stopping = true;
            registry
                .sessions
                .drain()
                .map(|(_, value)| value)
                .collect::<Vec<_>>()
        };
        for live in &sessions {
            live.cancel.cancel();
        }
        futures::future::join_all(sessions.iter().map(|live| live.closed.cancelled())).await;
    }
}
impl Drop for Terminals {
    fn drop(&mut self) {
        for live in self.registry.get_mut().sessions.values() {
            live.cancel.cancel();
        }
    }
}

impl App {
    async fn terminal_project(&self, id: ProjectId) -> Result<Project, AshError> {
        self.listed_project(id).await
    }
    pub async fn terminals(&self, project: ProjectId) -> Result<Vec<Terminal>, AshError> {
        self.terminal_project(project).await?;
        let mut registry = self.terminals.registry.lock();
        registry.retain_live();
        let mut terminals = registry
            .sessions
            .values()
            .filter(|s| s.terminal.project_id == project && !s.cancel.is_cancelled())
            .map(|s| s.terminal.clone())
            .collect::<Vec<_>>();
        terminals.sort_unstable_by(|a, b| a.title.cmp(&b.title));
        Ok(terminals)
    }
    pub async fn create_terminal(
        &self,
        project: ProjectId,
        id: TerminalId,
        session: Option<ash_core::SessionId>,
    ) -> Result<Terminal, AshError> {
        let _guard = match self.resources.host.sources.worktrees.as_ref() {
            Some(trees) => Some(trees.gate.lock().await),
            None => None,
        };
        let mut project = self.terminal_project(project).await?;
        if let Some(session) = session {
            let summary = self.read_session(session).await?;
            if summary.session.project_id != project.id {
                return Err(AppError::Forbidden.into());
            }
            let tree = summary.worktree.as_ref().ok_or(AppError::Conflict)?;
            let path = std::path::Path::new(&tree.directory);
            crate::worktree::Worktrees::required(self.resources.host.sources.worktrees.as_ref())?
                .verify(&project.directory, path, &tree.branch)
                .await?;
            project.directory = path.into();
        }
        #[cfg(unix)]
        {
            let shell = crate::config::terminal_shell("ASH_PROJECT_TERMINAL_SHELL")?;
            let terminals = self.terminals.clone();
            tokio::task::spawn_blocking(move || terminals.create(project, id, &shell))
                .await
                .map_err(io::Error::other)?
        }
        #[cfg(not(unix))]
        {
            let _ = (project, id);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native project terminals are not supported on this platform",
            )
            .into())
        }
    }
    pub async fn stop_terminal(&self, project: ProjectId, id: TerminalId) -> Result<(), AshError> {
        self.terminal_project(project).await?;
        let live = self
            .terminals
            .registry
            .lock()
            .sessions
            .get(&(project, id))
            .cloned();
        if let Some(live) = live {
            live.cancel.cancel();
            live.closed.cancelled().await;
            if let Some(error) = live.cleanup_error.get() {
                return Err(io::Error::other(error.clone()).into());
            }
        }
        Ok(())
    }
    pub async fn attach_terminal(
        &self,
        project: ProjectId,
        id: TerminalId,
    ) -> Result<TerminalAttachment, AshError> {
        self.ensure_open()?;
        let state = self
            .terminals
            .registry
            .lock()
            .sessions
            .get(&(project, id))
            .filter(|live| !live.cancel.is_cancelled() && !live.closed.is_cancelled())
            .cloned()
            .ok_or(AppError::NotFound)?;
        Ok(TerminalAttachment { state })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    use tokio::time::timeout;

    #[tokio::test]
    async fn project_and_host_capacity_are_enforced_until_shutdown_closes_admission() {
        let directory = tempfile::tempdir().unwrap();
        let terminals = Terminals::default();
        let shell = directory.path().join("idle-shell");
        std::fs::write(&shell, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
        let new_project = || Project {
            id: ProjectId::new(),
            directory: directory.path().to_owned(),
            name: None,
            archived: false,
        };
        for _ in 0..(PER_HOST / PER_PROJECT) {
            let project = new_project();
            for _ in 0..PER_PROJECT {
                terminals
                    .create(project.clone(), TerminalId::new(), &shell)
                    .unwrap();
            }
            assert!(matches!(
                terminals.create(project, TerminalId::new(), &shell),
                Err(AshError::App(AppError::Busy))
            ));
        }
        let project = new_project();
        assert!(matches!(
            terminals.create(project.clone(), TerminalId::new(), &shell),
            Err(AshError::App(AppError::Busy))
        ));
        timeout(Duration::from_secs(5), terminals.shutdown())
            .await
            .unwrap();
        assert!(matches!(
            terminals.create(project, TerminalId::new(), &shell),
            Err(AshError::App(AppError::StorageUnavailable))
        ));
    }
}
