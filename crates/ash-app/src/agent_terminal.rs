//! One supervised process per command. A yielded process belongs to its Ash session.
use crate::storage::Store;
use ash_core::{
    define_tool_with_options, AshError, CancellationToken, ContextUpdate, Extension, PartId,
    PrepareContext, PrepareOutput, SessionId, TerminalId, ToolContext, ToolContribution, ToolError,
    ToolOptions, ToolOutput, ToolPolicy, ToolPreview, ToolTimeout,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

mod condition;
mod logs;
mod process;
mod retention;
#[cfg(test)]
mod tests;

pub struct Terminal;

#[async_trait::async_trait]
impl crate::plugin::Plugin for Terminal {
    fn name(&self) -> &'static str {
        "terminal"
    }

    async fn prepare(&self, ctx: &mut crate::plugin::Execution<'_>) -> Result<(), AshError> {
        if ctx
            .profile
            .and_then(ash_agent::Profile::tools)
            .is_none_or(|names| names.iter().any(|name| NAMES.contains(&name.as_str())))
        {
            ctx.extension(Arc::new(AgentTerminalExtension::new(
                ctx.binding.store.clone(),
                ctx.working_directory()?.to_owned(),
                &ctx.config.data_dir,
            )));
        }
        Ok(())
    }
}

const MAX_SESSIONS: usize = 64;
const MAX_PER_OWNER: usize = 16;
pub(crate) const NAMES: [&str; 2] = ["exec_command", "write_stdin"];

type Registry = Mutex<HashMap<TerminalId, Arc<Session>>>;

#[derive(Clone, Default)]
pub(crate) struct AgentTerminalSessions {
    entries: Arc<Registry>,
    last_sweep: Arc<Mutex<Option<Instant>>>,
}

struct Session {
    id: TerminalId,
    owner: SessionId,
    root: SessionId,
    part: PartId,
    observer: Mutex<Option<PartId>>,
    pid: OnceLock<u32>,
    input: mpsc::Sender<Input>,
    interaction: tokio::sync::Mutex<()>,
    // Only a successful running response publishes the handle to the Agent.
    last_yield: Mutex<Option<Instant>>,
    stop: CancellationToken,
    close: CancellationToken,
    done: CancellationToken,
    outcome: OnceLock<Result<Status, String>>,
    output: Mutex<logs::Output>,
    output_path: PathBuf,
}

#[derive(Clone, Copy, Serialize, schemars::JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Status {
    Running { session_id: TerminalId, pid: u32 },
    Exited { exit_code: i32 },
    Signaled { signal: i32 },
    Cancelled,
    TimedOut,
}

impl Session {
    fn visible_to(&self, owner: SessionId) -> bool {
        self.owner == owner && !self.stop.is_cancelled() && self.last_yield.lock().is_some()
    }

    fn completion(&self) -> String {
        match self.outcome.get() {
            Some(Ok(Status::Exited { exit_code })) => format!("exited with code {exit_code}"),
            Some(Ok(Status::Signaled { signal })) => format!("terminated by signal {signal}"),
            Some(Ok(Status::TimedOut)) => "timed out".into(),
            Some(Ok(Status::Cancelled)) => "was cancelled".into(),
            _ => "failed during supervision".into(),
        }
    }
}

struct Input {
    chars: String,
    receipt: oneshot::Sender<std::io::Result<()>>,
}

// The tool owns this guard until the supervisor takes over. Only completed,
// uncollected commands survive the supervisor.
pub(crate) struct Registration {
    registry: Weak<Registry>,
    session: Arc<Session>,
    receiver: Option<mpsc::Receiver<Input>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let session = &self.session;
        if let Some(registry) = self.registry.upgrade() {
            let mut sessions = registry.lock();
            session.done.cancel();
            if session.stop.is_cancelled() || session.outcome.get().is_none() {
                sessions.remove(&session.id);
            }
        } else {
            session.done.cancel();
        }
    }
}

impl AgentTerminalSessions {
    pub(crate) fn reserve(
        &self,
        owner: SessionId,
        root: SessionId,
        log_root: &Path,
        part: PartId,
    ) -> Result<Registration, ToolError> {
        let mut sessions = self.entries.lock();
        let owner_full = sessions.values().filter(|s| s.owner == owner).count() >= MAX_PER_OWNER;
        if owner_full || sessions.len() >= MAX_SESSIONS {
            let oldest = sessions
                .values()
                // Evicting another owner's entry cannot free a per-owner slot.
                .filter(|s| !owner_full || s.owner == owner)
                .filter(|s| s.done.is_cancelled() && Arc::strong_count(s) == 1)
                .min_by_key(|s| *s.last_yield.lock())
                .map(|s| s.id)
                .ok_or_else(|| {
                    let limit = if owner_full { "per-session" } else { "global" };
                    ToolError::Execution(format!(
                        "{limit} command limit reached; finish a running command first"
                    ))
                })?;
            sessions.remove(&oldest);
        }
        let id = TerminalId::new();
        let (input, receiver) = mpsc::channel(1);
        let session = Arc::new(Session {
            id,
            owner,
            root,
            part,
            input,
            observer: Mutex::default(),
            pid: OnceLock::new(),
            interaction: tokio::sync::Mutex::new(()),
            last_yield: Mutex::default(),
            stop: CancellationToken::new(),
            close: CancellationToken::new(),
            done: CancellationToken::new(),
            outcome: OnceLock::new(),
            output: Mutex::default(),
            output_path: log_root.join(id.to_string()).join("output.log"),
        });
        sessions.insert(id, session.clone());
        Ok(Registration {
            registry: Arc::downgrade(&self.entries),
            session,
            receiver: Some(receiver),
        })
    }

    fn context(&self, owner: SessionId) -> Option<String> {
        let mut states: Vec<_> = self
            .entries
            .lock()
            .values()
            .filter(|s| s.visible_to(owner))
            .map(|s| {
                let done = s.done.is_cancelled();
                let state = if done {
                    s.completion()
                } else {
                    "running".into()
                };
                let hint = if s.interaction.try_lock().is_err() {
                    "; in_use"
                } else if done {
                    "; poll to collect"
                } else {
                    ""
                };
                format!("{} {state}{hint}", s.id)
            })
            .collect();
        states.sort_unstable();
        (!states.is_empty()).then(|| states.join("\n"))
    }

    fn cancel(&self, matches: impl Fn(&Session) -> bool) -> Vec<CancellationToken> {
        let mut wait = Vec::new();
        self.entries.lock().retain(|_, session| {
            if !matches(session) {
                return true;
            }
            session.stop.cancel();
            wait.push(session.done.clone());
            !session.done.is_cancelled()
        });
        wait
    }

    pub(crate) fn cancel_scope(&self, scope: SessionId) -> Vec<CancellationToken> {
        self.cancel(|s| s.owner == scope || s.root == scope)
    }

    pub(crate) fn cancel_owners(&self, owners: &std::collections::HashSet<SessionId>) {
        self.cancel(|s| owners.contains(&s.owner));
    }

    pub(crate) fn cancel_all(&self) -> Vec<CancellationToken> {
        self.cancel(|_| true)
    }
}

pub(crate) async fn wait_cleanup(done: Vec<CancellationToken>) -> bool {
    tokio::time::timeout(Duration::from_secs(2), async {
        for token in done {
            token.cancelled().await;
        }
    })
    .await
    .is_ok()
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecArgs {
    /// Run once in a fresh shell, including multiline scripts.
    cmd: String,
    /// Absolute path or relative to the workspace.
    cwd: Option<String>,
    /// Absolute path to a shell that accepts -c. Overrides the default for this call.
    shell: Option<PathBuf>,
    /// Pass -lc to load login configuration. Defaults to false.
    #[serde(default)]
    login: bool,
    /// Enable a PTY for interactive programs. Defaults to a pipe.
    #[serde(default)]
    tty: bool,
    /// Wait before yielding, default 10000 ms (250–30000).
    yield_time_ms: Option<u64>,
    /// Approximate preview budget. Default 10000.
    max_output_tokens: Option<usize>,
    /// Return early when unconsumed output matches literal text or {"regex":"pattern"}.
    wait_for: Option<condition::WaitFor>,
    /// Wake this Agent once if a yielded command finishes uncollected. Defaults to false.
    #[serde(default)]
    notify: bool,
    /// Optional hard runtime limit, independent of the yield window.
    timeout_ms: Option<std::num::NonZeroU64>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct StdinArgs {
    session_id: TerminalId,
    /// Raw input, with no implicit newline. Empty or omitted polls.
    #[serde(default)]
    chars: String,
    /// Poll 5000–300000 ms, or wait 250–30000 ms after input.
    yield_time_ms: Option<u64>,
    max_output_tokens: Option<usize>,
    /// Return early when unconsumed output matches literal text or {"regex":"pattern"}.
    wait_for: Option<condition::WaitFor>,
    /// Force termination of this command tree. Incompatible with nonempty input.
    #[serde(default)]
    close: bool,
}

#[derive(Clone)]
pub(crate) struct AgentTerminalExtension {
    store: Store,
    directory: Arc<Path>,
    log_root: Arc<Path>,
    shell: Result<Arc<Path>, Arc<str>>,
}

impl AgentTerminalExtension {
    pub(crate) fn new(store: Store, directory: PathBuf, data_dir: &Path) -> Self {
        Self {
            store,
            directory: directory.into(),
            log_root: data_dir.join("agent-terminal-logs").into(),
            shell: crate::config::terminal_shell("ASH_AGENT_TERMINAL_SHELL")
                .map(Arc::from)
                .map_err(|error| error.to_string().into()),
        }
    }

    async fn exec(&self, ctx: ToolContext, mut args: ExecArgs) -> Result<ToolOutput, ToolError> {
        let condition = args
            .wait_for
            .take()
            .map(condition::WaitFor::compile)
            .transpose()?;
        let shell = match args.shell.as_deref() {
            Some(path) if path.is_absolute() => path,
            Some(_) => {
                return Err(ToolError::Execution(
                    "shell must be an absolute executable path".into(),
                ))
            }
            None => self
                .shell
                .as_deref()
                .map_err(|e| ToolError::Execution(e.to_string()))?,
        };
        let cwd = match &args.cwd {
            Some(path) => ash_tools::resolve_working_directory(&self.directory, path).await?,
            None => self.directory.to_path_buf(),
        };
        let root =
            std::path::absolute(&self.log_root).map_err(|e| ToolError::Execution(e.to_string()))?;
        self.store.agent_terminals.maintain_logs(&root).await;
        let (registration, scope) = self.store.reserve_agent_terminal(ctx, root).await?;
        let session = registration.session.clone();
        let _guard = session.interaction.lock().await;
        let abort = session.stop.clone().drop_guard();
        let matched = session.output.lock().watch(condition);
        process::launch(registration, shell, &cwd, &args).await?;
        let wait = args.yield_time_ms.unwrap_or(10_000).clamp(250, 30_000);
        let output = self
            .collect(&session, wait, args.max_output_tokens, matched)
            .await?;
        if args.notify && !session.stop.is_cancelled() {
            self.notify_on_exit(scope, session.clone());
        }
        abort.disarm();
        Ok(output)
    }

    fn notify_on_exit(
        &self,
        scope: crate::session_publication::BranchScope,
        session: Arc<Session>,
    ) {
        let store = self.store.clone();
        tokio::spawn(async move {
            session.done.cancelled().await;
            // A foreground poll gets the first opportunity to collect the result.
            let _guard = session.interaction.lock().await;
            if session.stop.is_cancelled() || session.close.is_cancelled() {
                return;
            }
            let state = session.completion();
            let text = format!("Command {} {state}.", session.id);
            if let Err(error) = store
                .notify_command(scope, session.id, text, session.stop.clone())
                .await
            {
                tracing::warn!(%error, command_id = %session.id, "cannot enqueue command completion");
            }
        });
    }

    async fn stdin(&self, ctx: ToolContext, args: StdinArgs) -> Result<ToolOutput, ToolError> {
        if args.close && (!args.chars.is_empty() || args.wait_for.is_some()) {
            return Err(ToolError::Execution(
                "close cannot be combined with chars or wait_for".into(),
            ));
        }
        let condition = args.wait_for.map(condition::WaitFor::compile).transpose()?;
        let sessions = &self.store.agent_terminals.entries;
        let session = sessions
            .lock()
            .get(&args.session_id)
            .filter(|s| s.visible_to(ctx.session_id))
            .cloned()
            .ok_or_else(unknown)?;
        let _guard = session.interaction.lock().await;
        // A preceding poll may have taken the final result while this call waited.
        if session.stop.is_cancelled() {
            return Err(unknown());
        }
        *session.observer.lock() = Some(ctx.part_id);
        let poll = args.chars.is_empty() && !args.close;
        let matched = session.output.lock().watch(condition);
        // A cancelled or rejected write must not keep matching output indefinitely.
        let _stop_matching = matched.clone().map(CancellationToken::drop_guard);
        if args.close {
            session.close.cancel();
        } else if !poll {
            let (receipt, confirmed) = oneshot::channel();
            session
                .input
                .send(Input {
                    chars: args.chars,
                    receipt,
                })
                .await
                .map_err(|_| stdin_closed())?;
            confirmed
                .await
                .map_err(|_| stdin_closed())?
                .map_err(|error| ToolError::Execution(error.to_string()))?;
        }
        let (min, max) = if poll { (5000, 300_000) } else { (250, 30_000) };
        self.collect(
            &session,
            args.yield_time_ms.unwrap_or(min).clamp(min, max),
            args.max_output_tokens,
            matched,
        )
        .await
    }

    async fn collect(
        &self,
        session: &Session,
        wait: u64,
        tokens: Option<usize>,
        matched: Option<CancellationToken>,
    ) -> Result<ToolOutput, ToolError> {
        let start = Instant::now();
        let matched = async {
            match matched {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = matched => {},
            () = session.done.cancelled() => {},
            () = tokio::time::sleep(Duration::from_millis(wait)) => {},
        }
        if session.stop.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let status = if session.done.is_cancelled() {
            session.stop.cancel();
            self.store
                .agent_terminals
                .entries
                .lock()
                .remove(&session.id);
            session
                .outcome
                .get()
                .ok_or_else(unknown)?
                .as_ref()
                .copied()
                .map_err(|e| ToolError::Execution(e.clone()))?
        } else {
            Status::Running {
                session_id: session.id,
                pid: *session.pid.get().ok_or_else(unknown)?,
            }
        };
        let pending = session.output.lock().take();
        let output = pending.render(
            status,
            &session.output_path,
            start.elapsed(),
            tokens.unwrap_or(10_000),
        )?;
        if matches!(status, Status::Running { .. }) {
            *session.last_yield.lock() = Some(Instant::now());
        }
        Ok(output)
    }
}

fn unknown() -> ToolError {
    ToolError::Execution("unknown or already collected command session".into())
}

fn stdin_closed() -> ToolError {
    ToolError::Execution("stdin closed; poll to collect final output".into())
}

#[async_trait::async_trait]
impl Extension for AgentTerminalExtension {
    fn id(&self) -> &str {
        "agent_terminal"
    }
    fn tool_names(&self) -> &[&str] {
        &NAMES
    }

    async fn prepare(&self, ctx: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let exec = self.clone();
        let stdin = self.clone();
        let options = |preview| {
            ToolOptions {
                timeout: ToolTimeout::Disabled,
                preview,
                ..ToolOptions::default()
            }
            .with_json_output::<logs::Observation<'_>>()
        };
        let tools = vec![
            define_tool_with_options(
                NAMES[0],
                "Run a command in a fresh shell. Returns JSON with status, merged incremental output and output_path for read. A running command returns session_id, a normal exit returns exit_code. Use wait_for to return early on a marker and notify=true for a completion message after yielding. Long jobs need no TTY. Use tty=true only for input or terminal-aware programs, without full-screen UI.",
                options(|v| ToolPreview::fields(v, &["cmd"])),
                move |ctx, args| { let exec = exec.clone(); async move { exec.exec(ctx, args).await } },
            )?,
            define_tool_with_options(
                NAMES[1],
                "Poll a command or send raw characters to a PTY. Use Ctrl+C (U+0003) to interrupt either mode. Returns JSON with only new output. Poll once after exit for the final result. Use close=true to force termination.",
                options(|v| {
                    let action = if v["close"] == true { "关闭" } else if v["chars"].as_str().is_some_and(|s| !s.is_empty()) { "输入" } else { "轮询" };
                    ToolPreview::join(std::iter::once(action).chain(v["session_id"].as_str()))
                }),
                move |ctx, args| { let stdin = stdin.clone(); async move { stdin.stdin(ctx, args).await } },
            )?,
        ];
        let text = match &self.shell {
            Ok(shell) => format!(
                "exec_command defaults to {shell:?} with -c. Each command starts independently."
            ),
            Err(error) => {
                format!("Invalid default shell: {error}. Specify an absolute shell path.")
            }
        };
        Ok(PrepareOutput {
            sections: vec![
                ContextUpdate::Section {
                    source: self.id().into(),
                    key: "launch_shell".into(),
                    text: Some(text),
                },
                ContextUpdate::Section {
                    source: self.id().into(),
                    key: "command_sessions".into(),
                    text: self.store.agent_terminals.context(ctx.session_id),
                },
            ],
            tools: Some(ToolContribution {
                tools,
                policy: ToolPolicy::Selected,
            }),
        })
    }
}

/// A read-only view of the most recent command output, independent of model polls.
#[derive(Serialize)]
pub struct CommandPreview {
    #[serde(flatten)]
    status: Status,
    output: String,
}

impl crate::App {
    pub fn command_preview(
        &self,
        owner: SessionId,
        item: ash_core::ItemId,
    ) -> Option<CommandPreview> {
        let part = PartId::from(uuid::Uuid::from(item));
        let session = self
            .store
            .agent_terminals
            .entries
            .lock()
            .values()
            .find(|s| {
                s.owner == owner
                    && !s.stop.is_cancelled()
                    && (s.part == part || *s.observer.lock() == Some(part))
            })?
            .clone();
        let status = match session.outcome.get() {
            Some(Ok(status)) => *status,
            Some(Err(_)) => return None,
            None => Status::Running {
                session_id: session.id,
                pid: *session.pid.get()?,
            },
        };
        let output = session.output.lock().preview();
        Some(CommandPreview { status, output })
    }
}
