use super::{Script, Store, MAX_OUTPUT};
use ash_core::{
    CancellationToken, PartId, ToolContext, ToolDefinition, ToolError, ToolInvoker, ToolOutput,
};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

const EXEC_COMMAND: &str = "exec_command";
const NOTIFICATION_LIMIT: &str = "notification exceeds 64 KiB";

/// Result of one scheduled script execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScheduledOutput {
    pub text: String,
    pub notification: String,
    /// Persisted store/load values as a JSON object string.
    pub state: String,
}

/// Structured result returned by `tools.exec_command({cmd})`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecCommandOutput {
    pub output: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Host-supplied command runner for scheduled scripts.
#[async_trait::async_trait]
pub trait ScheduledInvoker: Send + Sync {
    async fn exec_command(
        &self,
        cmd: String,
        cancel: CancellationToken,
    ) -> Result<ExecCommandOutput, ToolError>;
}

/// Run `code` in a fresh QuickJS runtime without a foreground model.
///
/// Scheduled scripts expose only `tools.exec_command({cmd})`, `text`, `notify`,
/// `store`, `load` and `exit`. The `state` string is a JSON object loaded into
/// `store`/`load`; the final values are returned as `ScheduledOutput::state`.
/// `notify` and `text` accumulate independently and are bounded to 64 KiB each.
/// Cancellation interrupts both JavaScript computation and pending commands.
///
/// # Errors
///
/// Returns [`ToolError::Cancelled`] when `cancel` fires and [`ToolError::Execution`]
/// for invalid state, JavaScript errors, tool failures or limit violations.
pub async fn run_scheduled(
    code: String,
    state: String,
    cancel: CancellationToken,
    invoker: &dyn ScheduledInvoker,
) -> Result<ScheduledOutput, ToolError> {
    if cancel.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    let store = Store::from_json(&state)
        .await
        .map_err(|err| ToolError::Execution(format!("scheduled state: {err}")))?;
    let adapter = ScheduledAdapter::new(invoker);
    let mut script = Script::start_scheduled(cancel, code, &adapter, store.clone()).await?;
    let output = script.next(&adapter).await?;
    let state = store
        .to_json()
        .await
        .map_err(|err| ToolError::Execution(format!("scheduled state: {err}")))?;
    Ok(ScheduledOutput {
        text: output.text,
        notification: adapter.take_notification()?,
        state,
    })
}

struct ScheduledAdapter<'a> {
    invoker: &'a dyn ScheduledInvoker,
    notification: Mutex<Notification>,
}

impl<'a> ScheduledAdapter<'a> {
    fn new(invoker: &'a dyn ScheduledInvoker) -> Self {
        Self {
            invoker,
            notification: Mutex::new(Notification::default()),
        }
    }

    fn take_notification(&self) -> Result<String, ToolError> {
        self.notification
            .lock()
            .map(|mut notification| std::mem::take(&mut notification.text))
            .map_err(|_| ToolError::Execution("scheduled notification lock poisoned".into()))
    }
}

#[derive(Default)]
struct Notification {
    text: String,
    bytes: usize,
}

impl Notification {
    fn push(&mut self, value: String) -> Result<(), ToolError> {
        let newline = usize::from(!self.text.is_empty());
        let added = newline + value.len();
        if self.bytes + added > MAX_OUTPUT {
            return Err(ToolError::Execution(NOTIFICATION_LIMIT.into()));
        }
        if newline > 0 {
            self.text.push('\n');
        }
        self.text.push_str(&value);
        self.bytes += added;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecCommandArguments {
    cmd: String,
}

fn exec_command_definition() -> ToolDefinition {
    ToolDefinition {
        name: EXEC_COMMAND.into(),
        description: "Run a shell command. Returns JSON with output, stderr and exit_code.".into(),
        parameters_schema: serde_json::json!({
            "type": "object",
            "properties": { "cmd": { "type": "string" } },
            "required": ["cmd"],
            "additionalProperties": false
        }),
        output_schema: Some(serde_json::json!({
            "type": "object",
            "properties": {
                "output": { "type": "string" },
                "stderr": { "type": "string" },
                "exit_code": { "type": "integer" }
            },
            "required": ["output", "stderr", "exit_code"],
            "additionalProperties": false
        })),
    }
}

#[async_trait::async_trait]
impl ToolInvoker for ScheduledAdapter<'_> {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![exec_command_definition()]
    }

    async fn notify(&self, _parent: PartId, text: String) -> Result<(), ToolError> {
        self.notification
            .lock()
            .map_err(|_| ToolError::Execution("scheduled notification lock poisoned".into()))?
            .push(text)
    }

    async fn invoke(
        &self,
        parent: &ToolContext,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        if name != EXEC_COMMAND {
            return Err(ToolError::Execution(format!("unknown tool: {name}")));
        }
        let ExecCommandArguments { cmd } = serde_json::from_value(arguments).map_err(|err| {
            ToolError::Execution(format!("invalid exec_command arguments: {err}"))
        })?;
        let output = self
            .invoker
            .exec_command(cmd, parent.cancellation.clone())
            .await?;
        ToolOutput::json(&output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Mutex, time::Instant};

    struct TestInvoker {
        commands: Mutex<Vec<String>>,
    }

    impl TestInvoker {
        fn new() -> Self {
            Self {
                commands: Mutex::new(Vec::new()),
            }
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl ScheduledInvoker for TestInvoker {
        async fn exec_command(
            &self,
            cmd: String,
            _cancel: CancellationToken,
        ) -> Result<ExecCommandOutput, ToolError> {
            self.commands.lock().unwrap().push(cmd.clone());
            Ok(ExecCommandOutput {
                output: format!("ran {cmd}"),
                stderr: String::new(),
                exit_code: 0,
            })
        }
    }

    struct SlowInvoker;

    #[async_trait::async_trait]
    impl ScheduledInvoker for SlowInvoker {
        async fn exec_command(
            &self,
            _cmd: String,
            cancel: CancellationToken,
        ) -> Result<ExecCommandOutput, ToolError> {
            cancel.cancelled().await;
            Err(ToolError::Cancelled)
        }
    }

    struct CleanupInvoker {
        cleaned: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl ScheduledInvoker for CleanupInvoker {
        async fn exec_command(
            &self,
            _cmd: String,
            cancel: CancellationToken,
        ) -> Result<ExecCommandOutput, ToolError> {
            cancel.cancelled().await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.cleaned
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Err(ToolError::Cancelled)
        }
    }

    #[tokio::test]
    async fn runs_tools_and_keeps_text_notify_and_state_independent() {
        let invoker = TestInvoker::new();
        let output = run_scheduled(
            r#"
                const result = await tools.exec_command({ cmd: "echo hi" });
                text(result.output);
                notify("finished");
                store("last", result.exit_code);
                store("nested", { ok: true });
                text(load("count"));
            "#
            .into(),
            r#"{"count":41}"#.into(),
            CancellationToken::new(),
            &invoker,
        )
        .await
        .unwrap();
        assert_eq!(output.text, "ran echo hi\n41");
        assert_eq!(output.notification, "finished");
        let state: serde_json::Value = serde_json::from_str(&output.state).unwrap();
        assert_eq!(state["count"], 41);
        assert_eq!(state["last"], 0);
        assert_eq!(state["nested"]["ok"], true);
        assert_eq!(invoker.commands(), vec!["echo hi"]);
    }

    #[tokio::test]
    async fn awaits_parallel_tool_calls() {
        let invoker = TestInvoker::new();
        let output = run_scheduled(
            r#"
                const results = await Promise.all([
                  tools.exec_command({ cmd: "a" }),
                  tools.exec_command({ cmd: "b" }),
                ]);
                text(results.map(r => r.output).join(","));
            "#
            .into(),
            String::new(),
            CancellationToken::new(),
            &invoker,
        )
        .await
        .unwrap();
        assert_eq!(output.text, "ran a,ran b");
        assert_eq!(output.notification, "");
        assert_eq!(output.state, "{}");
    }

    #[tokio::test]
    async fn exposes_only_exec_command_and_no_background_or_image() {
        let invoker = TestInvoker::new();
        let output = run_scheduled(
            r#"
                text(typeof background);
                text(typeof image);
                text(typeof tools.exec_command);
                text(Object.keys(tools).join(","));
            "#
            .into(),
            String::new(),
            CancellationToken::new(),
            &invoker,
        )
        .await
        .unwrap();
        assert_eq!(output.text, "undefined\nundefined\nfunction\nexec_command");

        for code in [
            "background(() => {})",
            "image('data:image/png;base64,AA==');",
        ] {
            let result = run_scheduled(
                code.into(),
                String::new(),
                CancellationToken::new(),
                &invoker,
            )
            .await;
            assert!(matches!(result, Err(ToolError::Execution(_))));
        }
    }

    #[tokio::test]
    async fn rejects_unknown_arguments_and_tools() {
        let invoker = TestInvoker::new();
        let result = run_scheduled(
            "await tools.exec_command({ cmd: 'x', extra: true })".into(),
            String::new(),
            CancellationToken::new(),
            &invoker,
        )
        .await;
        assert!(matches!(result, Err(ToolError::Execution(_))));
        assert!(invoker.commands().is_empty());
    }

    #[tokio::test]
    async fn bounds_text_and_notification_independently() {
        let invoker = TestInvoker::new();
        let output = run_scheduled(
            format!("text('x'.repeat({MAX_OUTPUT})); notify('ok')"),
            String::new(),
            CancellationToken::new(),
            &invoker,
        )
        .await
        .unwrap();
        assert_eq!(output.text.len(), MAX_OUTPUT);
        assert_eq!(output.notification, "ok");

        for (code, message) in [
            (
                format!("text('x'.repeat({}))", MAX_OUTPUT + 1),
                "text output exceeds 64 KiB",
            ),
            (
                format!("notify('x'.repeat({}))", MAX_OUTPUT + 1),
                "notification exceeds 64 KiB",
            ),
            ("notify('  ')".into(), "empty notification"),
        ] {
            let result =
                run_scheduled(code, String::new(), CancellationToken::new(), &invoker).await;
            assert!(matches!(result, Err(ToolError::Execution(err)) if err.contains(message)));
        }
    }

    #[tokio::test]
    async fn validates_state_json() {
        let invoker = TestInvoker::new();
        for state in ["not json", "[]", "null"] {
            let result =
                run_scheduled("".into(), state.into(), CancellationToken::new(), &invoker).await;
            assert!(matches!(result, Err(ToolError::Execution(_))));
        }
        let output = run_scheduled("".into(), "   ".into(), CancellationToken::new(), &invoker)
            .await
            .unwrap();
        assert_eq!(output.state, "{}");
    }

    #[tokio::test]
    async fn exit_stops_the_script_and_keeps_output() {
        let invoker = TestInvoker::new();
        let output = run_scheduled(
            "text('before'); notify('note'); exit(); text('after')".into(),
            String::new(),
            CancellationToken::new(),
            &invoker,
        )
        .await
        .unwrap();
        assert_eq!(output.text, "before");
        assert_eq!(output.notification, "note");
    }

    #[tokio::test]
    async fn cancellation_interrupts_computation_and_pending_commands() {
        for code in [
            "while (true) {}",
            "await tools.exec_command({ cmd: 'slow' })",
        ] {
            let cancel = CancellationToken::new();
            let trigger = cancel.clone();
            let task = tokio::spawn(async move {
                run_scheduled(code.into(), String::new(), cancel, &SlowInvoker).await
            });
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            trigger.cancel();
            let start = Instant::now();
            let result = tokio::time::timeout(std::time::Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(result, Err(ToolError::Cancelled)));
            assert!(start.elapsed() < std::time::Duration::from_secs(2));
        }
    }

    #[tokio::test]
    async fn cancellation_waits_for_pending_command_cleanup() {
        let cleaned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let invoker = CleanupInvoker {
            cleaned: cleaned.clone(),
        };
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let task = tokio::spawn(async move {
            run_scheduled(
                "await tools.exec_command({ cmd: 'slow' })".into(),
                String::new(),
                cancel,
                &invoker,
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        trigger.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(result, Err(ToolError::Cancelled)));
        assert!(cleaned.load(std::sync::atomic::Ordering::SeqCst));
    }
}
