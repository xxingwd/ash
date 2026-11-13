//! tmux owns terminal processes; App owns their project identity.
use crate::{App, Project};
use ash_core::{AppError, AshError, ProjectId, TerminalId};
use serde::Serialize;
use std::{path::Path, process::Output, time::Duration};
use tokio::{process::Command, sync::Mutex};

#[derive(Debug, Clone, Serialize)]
pub struct Terminal {
    pub id: TerminalId,
    pub project_id: ProjectId,
    pub title: String,
}

/// Validated attachment target. Dropping an attach client never ends the session.
pub struct TerminalAttachment {
    pub socket_name: String,
    pub session: String,
}

pub(crate) struct Terminals {
    socket_name: String,
    operations: Mutex<()>,
}
impl Terminals {
    pub fn new(data_directory: &Path) -> Self {
        let identity = uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            data_directory.as_os_str().as_encoded_bytes(),
        );
        Self {
            socket_name: format!("ash-{identity}"),
            operations: Mutex::new(()),
        }
    }
    async fn command(&self, args: &[&str]) -> Result<Output, AshError> {
        let mut command = Command::new("tmux");
        command
            .args(["-u", "-L", &self.socket_name, "-f", "/dev/null"])
            .args(args)
            .env_remove("TMUX")
            .env_remove("TMUX_TMPDIR")
            .env_remove("NO_COLOR")
            .env("LC_MESSAGES", "C")
            .env("COLORTERM", "truecolor")
            .kill_on_drop(true);
        tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "tmux command timed out")
            })?
            .map_err(AshError::from)
    }
    async fn execute(&self, args: &[&str]) -> Result<(), AshError> {
        checked(self.command(args).await?).map(|_| ())
    }
    async fn list(&self, project: ProjectId) -> Result<Vec<Terminal>, AshError> {
        let output = self
            .command(&["list-sessions", "-F", "#{session_name}|#{@ash_title}"])
            .await?;
        // An instance with no live sessions has no tmux server. Other failures are errors.
        let error = String::from_utf8_lossy(&output.stderr);
        if !output.status.success()
            && (error.starts_with("no server running on ")
                || (error.starts_with("error connecting to ")
                    && error.contains("(No such file or directory)")))
        {
            return Ok(Vec::new());
        }
        let text = checked(output)?;
        let prefix = format!("{project}_");
        text.lines()
            .filter_map(|line| {
                let (name, title) = line.split_once('|')?;
                Some((name.strip_prefix(&prefix)?, title))
            })
            .map(|(id, title)| {
                Ok(Terminal {
                    id: id
                        .parse()
                        .map_err(|error| AshError::Config(Box::new(error)))?,
                    project_id: project,
                    title: title.into(),
                })
            })
            .collect()
    }
}
fn checked(output: Output) -> Result<String, AshError> {
    if !output.status.success() {
        return Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr).trim()).into());
    }
    String::from_utf8(output.stdout).map_err(|error| std::io::Error::other(error).into())
}
fn session(project: ProjectId, id: TerminalId) -> String {
    format!("{project}_{id}")
}
impl App {
    async fn terminal_project(&self, id: ProjectId) -> Result<Project, AshError> {
        self.projects()
            .await?
            .into_iter()
            .find(|project| project.id == id)
            .ok_or_else(|| AppError::NotFound.into())
    }
    pub async fn terminals(&self, project: ProjectId) -> Result<Vec<Terminal>, AshError> {
        self.terminal_project(project).await?;
        let _guard = self.terminals.operations.lock().await;
        self.terminals.list(project).await
    }
    pub async fn create_terminal(
        &self,
        project: ProjectId,
        id: TerminalId,
    ) -> Result<Terminal, AshError> {
        let project = self.terminal_project(project).await?;
        let _guard = self.terminals.operations.lock().await;
        let terminals = self.terminals.list(project.id).await?;
        if let Some(terminal) = terminals.iter().find(|terminal| terminal.id == id) {
            return Ok(terminal.clone());
        }
        let number = terminals
            .iter()
            .filter_map(|terminal| terminal.title.strip_prefix("终端 ")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let title = format!("终端 {number}");
        let name = session(project.id, id);
        let directory = project
            .directory
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 project directory"))?;
        self.terminals
            .execute(&[
                "new-session",
                "-d",
                "-s",
                &name,
                "-c",
                directory,
                ";",
                "set-option",
                "-t",
                &name,
                "@ash_title",
                &title,
                ";",
                "set-option",
                "-t",
                &name,
                "status",
                "off",
                ";",
                "set-option",
                "-t",
                &name,
                "window-size",
                "latest",
            ])
            .await?;
        Ok(Terminal {
            id,
            project_id: project.id,
            title,
        })
    }
    pub async fn stop_terminal(&self, project: ProjectId, id: TerminalId) -> Result<(), AshError> {
        self.terminal_project(project).await?;
        let _guard = self.terminals.operations.lock().await;
        if self
            .terminals
            .list(project)
            .await?
            .iter()
            .any(|terminal| terminal.id == id)
        {
            self.terminals
                .execute(&["kill-session", "-t", &format!("={}", session(project, id))])
                .await?;
        }
        Ok(())
    }
    pub async fn attach_terminal(
        &self,
        project: ProjectId,
        id: TerminalId,
    ) -> Result<TerminalAttachment, AshError> {
        if !self
            .terminals(project)
            .await?
            .iter()
            .any(|terminal| terminal.id == id)
        {
            return Err(AppError::NotFound.into());
        }
        Ok(TerminalAttachment {
            socket_name: self.terminals.socket_name.clone(),
            session: session(project, id),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppConfig, Models};
    use std::sync::Arc;

    struct ServerCleanup(String);
    impl Drop for ServerCleanup {
        fn drop(&mut self) {
            let _ = std::process::Command::new("tmux")
                .args(["-L", &self.0, "kill-server"])
                .env_remove("TMUX_TMPDIR")
                .output();
        }
    }
    async fn open(directory: &Path) -> App {
        let models = Models::from_config(serde_json::from_value(serde_json::json!({
            "providers": {"fixture": {"models": {"test": {"protocol": "openai", "context_window": 131072}}}}
        })).unwrap()).unwrap();
        App::open(
            AppConfig {
                data_dir: directory.into(),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap()
    }
    async fn pane(app: &App, project: ProjectId, terminal: TerminalId) -> String {
        checked(
            app.terminals
                .command(&[
                    "display-message",
                    "-p",
                    "-t",
                    &format!("={}", session(project, terminal)),
                    "#{pane_pid}",
                ])
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires tmux; run explicitly with --ignored"]
    async fn terminal_process_survives_app_restart_and_archive_until_explicit_stop() {
        let directory = tempfile::tempdir().unwrap();
        let app = open(directory.path()).await;
        let _cleanup = ServerCleanup(app.terminals.socket_name.clone());
        let project = app
            .create_project(directory.path().into(), None)
            .await
            .unwrap();
        let other_dir = directory.path().join("other");
        std::fs::create_dir(&other_dir).unwrap();
        let other = app.create_project(other_dir, None).await.unwrap();
        assert!(app.terminals(project.id).await.unwrap().is_empty());
        let id = TerminalId::new();
        let first = app.create_terminal(project.id, id).await.unwrap();
        let pid = pane(&app, project.id, id).await;
        assert_eq!(
            app.create_terminal(project.id, id).await.unwrap().id,
            first.id
        );
        assert_eq!(pane(&app, project.id, id).await, pid);
        assert!(app.attach_terminal(other.id, id).await.is_err());
        assert!(app.terminals(other.id).await.unwrap().is_empty());
        app.update_project(project.id, None, true).await.unwrap();
        assert_eq!(pane(&app, project.id, id).await, pid);
        app.shutdown().await.unwrap();
        drop(app);
        let restored = open(directory.path()).await;
        assert_eq!(restored.terminals(project.id).await.unwrap()[0].id, id);
        assert_eq!(pane(&restored, project.id, id).await, pid);
        restored.stop_terminal(project.id, id).await.unwrap();
        assert!(restored.terminals(project.id).await.unwrap().is_empty());
        restored.stop_terminal(project.id, id).await.unwrap();
        restored.shutdown().await.unwrap();
    }
}
