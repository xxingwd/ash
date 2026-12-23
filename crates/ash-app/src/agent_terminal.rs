//! Private command sessions with disk logs. Live process identities are not persisted.
use crate::storage::Store;
use ash_core::{
    define_tool, define_tool_with_options, AshError, CancellationToken, ContextUpdate, Extension,
    PrepareContext, PrepareOutput, SessionId, TerminalId, ToolContext, ToolContribution, ToolError,
    ToolOptions, ToolPolicy, ToolPreview,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

mod logs;
mod process;
use logs::LogPaths;
#[cfg(test)]
mod tests;

const LIVE_LIMIT: usize = 16;
const INPUT_QUEUE: usize = 8;
const LINE_LIMIT: usize = 8192;
const STREAM_LIMIT: usize = 16 * 1024;
const OBSERVE: Duration = Duration::from_millis(200);
const CLEANUP_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone, Default)]
pub(crate) struct AgentTerminalSessions(Arc<Mutex<HashMap<TerminalId, Arc<Session>>>>);

struct Session {
    id: TerminalId,
    owner: SessionId,
    root: SessionId,
    launch_shell: Arc<Path>,
    pid: Mutex<Option<u32>>,
    stop: CancellationToken,
    done: CancellationToken,
    cleanup_error: OnceLock<std::io::Error>,
    input: mpsc::Sender<Submission>,
    logs: LogPaths,
    offsets: Mutex<[u64; 2]>,
}

struct Submission {
    line: String,
    cancellation: CancellationToken,
    written: oneshot::Sender<std::io::Result<()>>,
}

// Created before spawning. Either the tool drops it or a supervisor takes ownership,
// so cancellation cannot leave a process outside the registry.
pub(crate) struct Registration {
    registry: Weak<Mutex<HashMap<TerminalId, Arc<Session>>>>,
    session: Arc<Session>,
    receiver: Option<mpsc::Receiver<Submission>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.session.request_close(false);
        if let Some(registry) = self.registry.upgrade() {
            registry.lock().remove(&self.session.id);
        }
        self.session.done.cancel();
    }
}

#[derive(Default, Serialize)]
struct Output {
    #[serde(skip_serializing_if = "String::is_empty")]
    stdout: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    stderr: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Running,
    Exited,
    Closed,
}

#[derive(Serialize)]
struct Summary {
    id: TerminalId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    status: Status,
    launch_shell: String,
    #[serde(flatten)]
    logs: LogPaths,
}

type SubmissionReceipt = oneshot::Receiver<std::io::Result<()>>;

impl Session {
    fn summary(&self, pid: Option<u32>, status: Status) -> Summary {
        Summary {
            id: self.id,
            pid,
            status,
            launch_shell: self.launch_shell.to_string_lossy().into_owned(),
            logs: self.logs.clone(),
        }
    }

    fn preview(&self) -> std::io::Result<Output> {
        self.logs.preview(&mut self.offsets.lock())
    }

    fn live_pid(&self) -> Option<u32> {
        let pid = self.pid.lock();
        if self.stop.is_cancelled() {
            None
        } else {
            *pid
        }
    }

    fn request_close(&self, live_only: bool) -> bool {
        let mut pid = self.pid.lock();
        if live_only && (pid.is_none() || self.stop.is_cancelled()) {
            return false;
        }
        *pid = None;
        self.stop.cancel();
        true
    }

    fn enqueue_live(
        &self,
        ctx: &ToolContext,
        line: String,
    ) -> Result<SubmissionReceipt, ToolError> {
        if self.live_pid().is_none() {
            return Err(not_live());
        }
        self.enqueue(ctx, line)
    }

    fn enqueue(&self, ctx: &ToolContext, line: String) -> Result<SubmissionReceipt, ToolError> {
        if ctx.cancellation.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let (written, result) = oneshot::channel();
        let item = Submission {
            line,
            cancellation: ctx.cancellation.clone(),
            written,
        };
        self.input.try_send(item).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => {
                ToolError::Execution("terminal input queue is full; this line was not sent".into())
            }
            mpsc::error::TrySendError::Closed(_) => not_live(),
        })?;
        Ok(result)
    }
}

async fn confirm_submission(receipt: SubmissionReceipt) -> Result<(), ToolError> {
    match receipt.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(ToolError::Execution(format!(
            "cannot submit terminal input; delivery may be partial: {error}"
        ))),
        Err(_) => Err(ToolError::Execution(
            "terminal stopped before confirming input; delivery may be partial".into(),
        )),
    }
}

impl AgentTerminalSessions {
    pub(crate) fn reserve(
        &self,
        owner: SessionId,
        root: SessionId,
        log_root: &Path,
        launch_shell: Arc<Path>,
    ) -> Result<Registration, ToolError> {
        let mut registry = self.0.lock();
        if registry.len() == LIVE_LIMIT {
            return Err(ToolError::Execution(
                "live terminal session limit reached".into(),
            ));
        }
        let id = TerminalId::new();
        let (input, receiver) = mpsc::channel(INPUT_QUEUE);
        let session = Arc::new(Session {
            id,
            owner,
            root,
            launch_shell,
            input,
            pid: Mutex::new(None),
            stop: CancellationToken::new(),
            done: CancellationToken::new(),
            cleanup_error: OnceLock::new(),
            logs: LogPaths::new(&log_root.join(id.to_string())),
            offsets: Mutex::default(),
        });
        registry.insert(id, session.clone());
        Ok(Registration {
            registry: Arc::downgrade(&self.0),
            session,
            receiver: Some(receiver),
        })
    }

    fn lookup(&self, owner: SessionId, id: TerminalId) -> Result<Arc<Session>, ToolError> {
        self.0
            .lock()
            .get(&id)
            .filter(|entry| entry.owner == owner)
            .cloned()
            .ok_or_else(not_live)
    }

    fn list(&self, ctx: &ToolContext) -> Vec<Summary> {
        let mut entries: Vec<_> = self
            .0
            .lock()
            .values()
            .filter(|entry| entry.owner == ctx.session_id)
            .filter_map(|entry| {
                entry
                    .live_pid()
                    .map(|pid| entry.summary(Some(pid), Status::Running))
            })
            .collect();
        entries.sort_unstable_by_key(|entry| entry.id);
        entries
    }

    fn cancel(&self, matches: impl Fn(&Session) -> bool) -> Vec<CancellationToken> {
        self.0
            .lock()
            .values()
            .filter(|entry| matches(entry))
            .map(|entry| {
                entry.request_close(false);
                entry.done.clone()
            })
            .collect()
    }

    pub(crate) fn cancel_scope(&self, scope: SessionId) -> Vec<CancellationToken> {
        self.cancel(|entry| entry.owner == scope || entry.root == scope)
    }

    pub(crate) fn cancel_owners(&self, owners: &std::collections::HashSet<SessionId>) {
        self.cancel(|entry| owners.contains(&entry.owner));
    }

    pub(crate) fn cancel_all(&self) -> Vec<CancellationToken> {
        self.cancel(|_| true)
    }
}

pub(crate) async fn wait_cleanup(done: Vec<CancellationToken>) -> bool {
    tokio::time::timeout(CLEANUP_WAIT, async {
        for session in done {
            session.cancelled().await;
        }
    })
    .await
    .is_ok()
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    /// One line of input. Required unless closing an existing session.
    command: Option<String>,
    id: Option<TerminalId>,
    /// Set true with id alone to close the session and its local descendants.
    #[serde(default)]
    close: bool,
    /// Starting directory for a new session only (relative to the bound workspace or absolute).
    cwd: Option<String>,
    #[serde(default)]
    background: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {}

#[derive(Serialize)]
struct Observation {
    #[serde(flatten)]
    summary: Summary,
    #[serde(flatten)]
    output: Output,
}

pub(crate) const NAMES: [&str; 2] = ["terminal_exec", "terminal_list"];

/// Supplies session tools under the Harness's usual Profile selection.
#[derive(Clone)]
pub(crate) struct AgentTerminalExtension {
    store: Store,
    directory: Arc<Path>,
    log_root: Arc<Path>,
    launch_shell: Result<Arc<Path>, Arc<str>>,
}

impl AgentTerminalExtension {
    pub(crate) fn new(store: Store, directory: PathBuf, data_dir: &Path) -> Self {
        Self {
            store,
            directory: directory.into(),
            log_root: data_dir.join("agent-terminal-logs").into(),
            launch_shell: crate::config::terminal_shell("ASH_AGENT_TERMINAL_SHELL")
                .map(Arc::from)
                .map_err(|error| error.to_string().into()),
        }
    }

    async fn exec(&self, ctx: ToolContext, args: ExecArgs) -> Result<String, ToolError> {
        let ExecArgs {
            command,
            id,
            close,
            cwd,
            background,
        } = args;
        if close {
            let (Some(id), None, None, false) = (id, command, cwd, background) else {
                return Err(ToolError::Execution(
                    "close=true requires a terminal id alone, without command, cwd or background=true".into(),
                ));
            };
            return self.close(ctx.session_id, id).await;
        }
        let mut command = command
            .ok_or_else(|| ToolError::Execution("command is required unless close=true".into()))?;
        if command.len() > LINE_LIMIT || command.contains(['\r', '\n', '\0']) {
            return Err(ToolError::Execution(format!(
                "terminal input must be one line of at most {LINE_LIMIT} bytes, without CR, LF or NUL"
            )));
        }
        command.push('\n');
        let (session, receipt, unsubmitted) = match (id, cwd.as_deref()) {
            (Some(_), Some(_)) => {
                return Err(ToolError::Execution(
                    "cwd can only be set when starting a new terminal session (omit id)".into(),
                ));
            }
            (Some(id), None) => {
                let session = self.store.agent_terminals.lookup(ctx.session_id, id)?;
                let receipt = session.enqueue_live(&ctx, command)?;
                (session, receipt, None)
            }
            (None, cwd) => {
                let launch_shell = self
                    .launch_shell
                    .as_ref()
                    .map_err(|error| ToolError::Execution(error.to_string()))?;
                let requested_directory = match cwd {
                    Some(cwd) => {
                        Some(ash_tools::resolve_working_directory(&self.directory, cwd).await?)
                    }
                    None => None,
                };
                let directory = requested_directory.as_deref().unwrap_or(&self.directory);
                let log_root = std::path::absolute(&self.log_root).map_err(|error| {
                    ToolError::Execution(format!("cannot resolve terminal logs: {error}"))
                })?;
                let registration = self
                    .store
                    .reserve_agent_terminal(ctx.clone(), log_root, launch_shell.clone())
                    .await?;
                let session = registration.session.clone();
                let receipt = session.enqueue(&ctx, command)?;
                let abort = session.stop.clone().drop_guard();
                process::launch(registration, directory)?;
                (session, receipt, Some(abort))
            }
        };
        confirm_submission(receipt).await?;
        if let Some(abort) = unsubmitted {
            abort.disarm();
        }
        let output = if background {
            Output::default()
        } else {
            tokio::select! {
                () = session.done.cancelled() => {},
                () = tokio::time::sleep(OBSERVE) => {},
            }
            let session = session.clone();
            tokio::task::spawn_blocking(move || session.preview())
                .await
                .map_err(|error| {
                    ToolError::Execution(format!(
                        "input was submitted but terminal preview was interrupted: {error}"
                    ))
                })?
                .map_err(|error| {
                    ToolError::Execution(format!(
                        "input was submitted but terminal logs could not be read: {error}"
                    ))
                })?
        };
        let pid = session.live_pid();
        let summary = session.summary(
            pid,
            if pid.is_some() {
                Status::Running
            } else {
                Status::Exited
            },
        );
        json(&Observation { summary, output })
    }

    async fn close(&self, owner: SessionId, id: TerminalId) -> Result<String, ToolError> {
        let session = self.store.agent_terminals.lookup(owner, id)?;
        if !session.request_close(true) {
            return Err(not_live());
        }
        if !wait_cleanup(vec![session.done.clone()]).await {
            return Err(ToolError::Execution(
                "terminal cleanup is still in progress".into(),
            ));
        }
        if let Some(error) = session.cleanup_error.get() {
            return Err(ToolError::Execution(error.to_string()));
        }
        json(&session.summary(None, Status::Closed))
    }
}

#[async_trait::async_trait]
impl Extension for AgentTerminalExtension {
    fn id(&self) -> &str {
        "agent_terminal"
    }

    fn tool_names(&self) -> &[&str] {
        &NAMES
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let exec = self.clone();
        let sessions = self.store.agent_terminals.clone();
        let tools = vec![
            define_tool_with_options(
                NAMES[0],
                "Send command as one line and Enter to a private shell without a TTY. Omit id to start in the workspace or specify cwd for a new session. Supply id to send input to the current reader. By default, briefly collect available output. Set background=true to return immediately after submission. Use read on stdout_path and stderr_path for session logs. To close the session and its local process tree, pass only id and close=true. Logs remain after exit.",
                ToolOptions::with_preview(|input| {
                    if input["close"] == true {
                        ToolPreview::join(std::iter::once("关闭").chain(input["id"].as_str()))
                    } else {
                        ToolPreview::fields(input, &["command"])
                    }
                }),
                move |ctx, args| { let exec = exec.clone(); async move { exec.exec(ctx, args).await } },
            )?,
            define_tool(
                NAMES[1],
                "List only your live private command sessions. The pid is the host session process, not the last command or a remote process. Use id, not pid, for control.",
                move |ctx, _: ListArgs| { let output = json(&sessions.list(&ctx)); async move { output } },
            )?,
        ];
        let text = match &self.launch_shell {
            Ok(shell) => {
                let syntax = match shell.file_name().and_then(|name| name.to_str()) {
                    Some("bash") => " Use Bash syntax.",
                    Some("pwsh") => " Use PowerShell syntax.",
                    _ => "",
                };
                format!(
                    "New terminal_exec sessions launch {shell:?}.{syntax} The launch_shell field records the startup executable, not what is currently reading input in an existing session."
                )
            }
            Err(error) => format!("Cannot start new terminal_exec sessions: {error}. Existing sessions are unaffected."),
        };
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Section {
                source: self.id().into(),
                key: "launch_shell".into(),
                text: Some(text),
            }],
            tools: Some(ToolContribution {
                tools,
                policy: ToolPolicy::Selected,
            }),
        })
    }
}

fn not_live() -> ToolError {
    ToolError::Execution("no accessible live terminal session for this id".into())
}

fn json(value: &impl Serialize) -> Result<String, ToolError> {
    serde_json::to_string(value).map_err(|error| ToolError::Execution(error.to_string()))
}
