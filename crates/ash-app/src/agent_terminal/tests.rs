use super::*;
use crate::{App, AppConfig, Models, SessionArchiveTarget};
use ash_core::{
    ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, PartId, ProjectId, ProtocolError,
    StopReason, ToolCallId, TurnId,
};
use serde_json::{json, Value};
use tokio::sync::Notify;

mod ssh;

type ToolResult = Result<Value, String>;

#[derive(Default)]
struct FixtureModel {
    results: Mutex<HashMap<ItemId, ToolResult>>,
    held: Notify,
    tools: Mutex<HashMap<ItemId, Vec<String>>>,
    launch_context: Mutex<Option<String>>,
}

#[derive(Deserialize)]
struct Request {
    key: ItemId,
    tool: String,
    args: Value,
    hold: bool,
}

impl ModelClient for FixtureModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, items) = request.context.current().unwrap();
        let text = input.content.last().unwrap().display_text();
        let request_data: Request = serde_json::from_str(&text).unwrap();
        self.tools.lock().insert(
            request_data.key,
            request.tools.iter().map(|t| t.name.clone()).collect(),
        );
        let events = if let Some(call) = items.iter().find_map(|item| item.tool_call()) {
            let result = call
                .result
                .as_ref()
                .map(|output| {
                    if matches!(request_data.tool.as_str(), "read" | "edit") {
                        Value::String(output.text.clone())
                    } else {
                        serde_json::from_str(&output.text).unwrap()
                    }
                })
                .map_err(Clone::clone);
            self.results.lock().insert(request_data.key, result);
            if request_data.hold {
                self.held.notify_one();
                return Ok(Box::pin(futures::stream::pending()));
            }
            vec![ModelEvent::Text("fixture completed".into())]
        } else {
            *self.launch_context.lock() =
                request
                    .context
                    .effective_context()
                    .iter()
                    .find_map(|record| match &record.update {
                        ContextUpdate::Section { source, key, text }
                            if source == "agent_terminal" && key == "launch_shell" =>
                        {
                            text.clone()
                        }
                        _ => None,
                    });
            assert!(request
                .tools
                .iter()
                .any(|tool| tool.name == request_data.tool));
            vec![ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: request_data.tool,
                arguments: request_data.args.to_string(),
            }]
        };
        Ok(Box::pin(futures::stream::iter(
            events
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

struct Fixture {
    app: App,
    model: Arc<FixtureModel>,
    project: ProjectId,
    directory: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    async fn open() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("workspace");
        std::fs::create_dir_all(directory.join("subdir")).unwrap();
        let model = Arc::new(FixtureModel::default());
        let models = Models::from_config(
            serde_json::from_value(json!({"providers":{"test":{
                "api_key":"test", "models":{"model":{"protocol":"openai","context_window":200000}}
            }}}))
            .unwrap(),
        )
        .unwrap()
        .with_client("test/model", model.clone())
        .unwrap();
        let app = App::open(
            AppConfig {
                data_dir: temp.path().join("store"),
                ..Default::default()
            },
            Arc::new(models),
        )
        .await
        .unwrap();
        let project = app
            .create_project(directory.clone(), None)
            .await
            .unwrap()
            .id;
        Self {
            app,
            model,
            project,
            directory,
            _temp: temp,
        }
    }

    async fn create_session(&self) -> SessionId {
        self.create_role("default").await
    }

    async fn create_role(&self, role: &str) -> SessionId {
        let id = SessionId::new();
        self.app
            .create_session_with_config(
                id,
                self.project,
                ash_agent::AgentConfig::new(
                    ash_core::ModelId::new("test/model"),
                    Some(ash_agent::Profile::builtin(role).unwrap()),
                    None,
                ),
            )
            .await
            .unwrap();
        id
    }

    async fn issue(&self, session: SessionId, tool: &str, args: Value, hold: bool) -> ItemId {
        let key = ItemId::new();
        let branch = self
            .app
            .read_session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id;
        self.app
            .send(
                branch,
                key,
                json!({"key": key, "tool": tool, "args": args, "hold": hold})
                    .to_string()
                    .into(),
                ash_core::InputMode::Followup,
            )
            .await
            .unwrap();
        key
    }

    async fn call(&self, session: SessionId, tool: &str, args: Value) -> ToolResult {
        let key = self.issue(session, tool, args, false).await;
        tokio::time::timeout(Duration::from_secs(5), self.app.drain(session))
            .await
            .unwrap()
            .unwrap();
        self.model.results.lock().remove(&key).unwrap()
    }

    async fn exec(&self, session: SessionId, args: Value) -> Value {
        self.call(session, "terminal_exec", args).await.unwrap()
    }

    async fn list(&self, session: SessionId) -> Value {
        self.call(session, "terminal_list", json!({}))
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn history_preserves_commands_and_confirmed_edit_counts() {
    use crate::session::{HistoryCut, HistoryDirection, HistoryRead};
    let fixture = Fixture::open().await;
    let scope = fixture
        .app
        .create_session(SessionId::new(), fixture.project, None)
        .await
        .unwrap();
    let owner = scope.session_id;
    std::fs::write(fixture.directory.join("a.txt"), "one\ntwo\n").unwrap();
    fixture
        .call(owner, "read", json!({"path":"a.txt","offset":1,"limit":2}))
        .await
        .unwrap();
    fixture
        .call(
            owner,
            "edit",
            json!({"path":"a.txt","edits":[{"oldText":"two","newText":"three\nfour"}]}),
        )
        .await
        .unwrap();
    let shell = fixture
        .exec(
            owner,
            json!({"command":"pwd","cwd":"subdir","background":true}),
        )
        .await;
    fixture.list(owner).await;
    fixture
        .exec(owner, json!({"id":shell["id"],"close":true}))
        .await;
    let page = fixture
        .app
        .history(
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 30,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        page.tool_previews(),
        [
            "a.txt:1–2",
            "a.txt · +2 −1",
            "pwd",
            "",
            &format!("关闭 · {}", shell["id"].as_str().unwrap())
        ]
    );
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn first_model_request_reports_the_executable_used_for_new_sessions() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let shell = crate::config::terminal_shell("ASH_AGENT_TERMINAL_SHELL").unwrap();
    let opened = fixture
        .exec(owner, json!({"command":"printf '%s\\n' \"$0\""}))
        .await;
    let context = fixture.model.launch_context.lock().take().unwrap();
    assert!(
        context.contains(&format!("New terminal_exec sessions launch {shell:?}.")),
        "{context}"
    );
    assert_eq!(
        context.contains("Use Bash syntax."),
        shell.file_name().is_some_and(|name| name == "bash")
    );
    assert_eq!(opened["stdout"], format!("{}\n", shell.display()));
    assert_eq!(opened["launch_shell"], shell.to_str().unwrap());
    assert_eq!(
        fixture.list(owner).await[0]["launch_shell"],
        opened["launch_shell"]
    );
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bash_state_persists_across_turns_but_not_across_terminal_ids() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let first = fixture
        .exec(
            owner,
            json!({"command":"cd subdir; answer=kept", "background":true}),
        )
        .await;
    let reused = fixture
        .exec(
            owner,
            json!({"id":first["id"],"command":"pwd; printf '%s\\n' \"$answer\"; [[ -n $BASH_VERSION ]] && printf bash"}),
        )
        .await;
    assert_eq!(reused["pid"], first["pid"]);
    assert_eq!(
        reused["stdout"],
        format!("{}/subdir\nkept\nbash", fixture.directory.display())
    );
    let second = fixture
        .exec(
            owner,
            json!({"command":"pwd; printf '%s\\n' \"${answer-unset}\""}),
        )
        .await;
    assert_ne!(second["id"], first["id"]);
    assert_eq!(
        second["stdout"],
        format!("{}\nunset\n", fixture.directory.display())
    );
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn new_sessions_resolve_cwd_with_the_bash_rules() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    std::os::unix::fs::symlink("..", fixture.directory.join("linked")).unwrap();
    for (cwd, expected) in [
        ("subdir", fixture.directory.join("subdir")),
        (
            fixture._temp.path().to_str().unwrap(),
            fixture._temp.path().to_owned(),
        ),
        ("..", fixture._temp.path().to_owned()),
        ("linked", fixture._temp.path().to_owned()),
    ] {
        let started = fixture
            .exec(owner, json!({"command":"pwd; exit", "cwd":cwd}))
            .await;
        assert_eq!(started["stdout"], format!("{}\n", expected.display()));
    }
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_cwd_does_not_start_a_session() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    std::fs::write(fixture.directory.join("file"), "not a directory").unwrap();
    for (cwd, message) in [
        ("file", "not a directory"),
        ("missing", "cannot access working directory"),
    ] {
        let error = fixture
            .call(owner, "terminal_exec", json!({"command":":", "cwd":cwd}))
            .await
            .unwrap_err();
        assert!(error.contains(message), "{error}");
    }
    assert_eq!(fixture.list(owner).await, json!([]));
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cwd_with_an_existing_id_is_rejected_without_sending_input() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let started = fixture
        .exec(
            owner,
            json!({"command":"value=kept", "cwd":"subdir", "background":true}),
        )
        .await;
    let error = fixture
        .call(
            owner,
            "terminal_exec",
            json!({"id":started["id"], "command":"value=changed", "cwd":".."}),
        )
        .await
        .unwrap_err();
    assert!(error.contains("omit id"), "{error}");
    let resumed = fixture
        .exec(
            owner,
            json!({"id":started["id"], "command":"pwd; printf '%s\\n' \"$value\"; exit"}),
        )
        .await;
    assert_eq!(
        resumed["stdout"],
        format!("{}/subdir\nkept\n", fixture.directory.display())
    );
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_close_arguments_leave_the_terminal_untouched() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let opened = fixture
        .exec(owner, json!({"command":"value=kept","background":true}))
        .await;
    let id = &opened["id"];
    for args in [
        json!({"close":true}),
        json!({"id":id,"close":true,"command":"value=changed"}),
        json!({"id":id,"close":true,"cwd":"subdir"}),
        json!({"id":id,"close":true,"background":true}),
        json!({"id":id}),
    ] {
        assert!(fixture.call(owner, "terminal_exec", args).await.is_err());
    }
    assert_eq!(fixture.list(owner).await, json!([opened]));
    let result = fixture
        .exec(owner, json!({"id":id,"command":"echo $value; exit"}))
        .await;
    assert_eq!(result["stdout"], "kept\n");
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn tool_ids_are_private_and_cannot_fall_back_to_new_sessions_or_pids() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let outsider = fixture.create_session().await;
    let opened = fixture
        .exec(owner, json!({"command":":", "background":true}))
        .await;
    assert_eq!(fixture.list(owner).await, json!([opened]));
    assert_eq!(fixture.list(outsider).await, json!([]));
    for id in [opened["id"].clone(), json!(TerminalId::new())] {
        assert!(fixture
            .call(outsider, "terminal_exec", json!({"id":id,"command":":"}))
            .await
            .is_err());
        assert!(fixture
            .call(outsider, "terminal_exec", json!({"close":true,"id":id}))
            .await
            .is_err());
    }
    assert_eq!(fixture.list(outsider).await, json!([]));
    assert!(fixture
        .call(
            owner,
            "terminal_exec",
            json!({"close":true,"id":opened["pid"]})
        )
        .await
        .is_err());
    let closed = fixture
        .exec(owner, json!({"id":opened["id"],"close":true}))
        .await;
    assert_reaped(opened["pid"].as_u64().unwrap());
    assert_eq!(
        closed,
        json!({
            "id": opened["id"],
            "status": "closed",
            "launch_shell": opened["launch_shell"],
            "stdout_path": opened["stdout_path"],
            "stderr_path": opened["stderr_path"],
        })
    );
    assert_eq!(fixture.list(owner).await, json!([]));
    assert!(fixture
        .call(
            owner,
            "terminal_exec",
            json!({"close":true,"id":opened["id"]})
        )
        .await
        .is_err());
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_wait_window_does_not_claim_completion_and_the_foreground_reader_gets_the_next_line() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let waiting = fixture.exec(owner, json!({"command":"printf 'waiting\\n'; IFS= read -r value; printf 'read=%s\\n' \"$value\""})).await;
    assert_eq!(waiting["stdout"], "waiting\n");
    assert_eq!(waiting["status"], "running");
    let resumed = fixture
        .exec(
            owner,
            json!({"id":waiting["id"],"command":"input with spaces"}),
        )
        .await;
    assert_eq!(resumed["stdout"], "read=input with spaces\n");
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_one_turn_keeps_a_terminal_that_already_took_input() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let key = fixture
        .issue(
            owner,
            "terminal_exec",
            json!({"command":"persist=kept", "background":true}),
            true,
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), fixture.model.held.notified())
        .await
        .unwrap();
    let opened = fixture.model.results.lock().remove(&key).unwrap().unwrap();
    let session = fixture.app.read_session(owner).await.unwrap();
    let scope = crate::session_publication::BranchScope {
        session_id: owner,
        branch_id: session.session.selected_branch_id,
    };
    let active = fixture
        .app
        .watch_session(scope)
        .await
        .unwrap()
        .snapshot()
        .baseline
        .execution_id
        .unwrap();
    fixture.app.cancel(owner, active).await.unwrap();
    fixture.app.drain(owner).await.unwrap();
    let resumed = fixture
        .exec(
            owner,
            json!({"id":opened["id"],"command":"printf '%s\\n' \"$persist\""}),
        )
        .await;
    assert_eq!(resumed["stdout"], "kept\n");
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_archive_delete_and_shutdown_reap_their_own_sessions() {
    let fixture = Fixture::open().await;
    let mut pending = Vec::new();
    for _ in 0..6 {
        let owner = fixture.create_session().await;
        let result = fixture
            .exec(owner, json!({"command":":", "background":true}))
            .await;
        pending.push((owner, result["pid"].as_u64().unwrap()));
    }
    let [(stopped, stopped_pid), (archived, archived_pid), (batch1, batch1_pid), (batch2, batch2_pid), (deleted, deleted_pid), (shutdown, shutdown_pid)] =
        pending.try_into().unwrap();
    fixture.app.stop(stopped).await.unwrap();
    assert_reaped(stopped_pid);

    let app = &fixture.app;
    let revision = |owner| async move { app.read_session(owner).await.unwrap().session.revision };
    fixture
        .app
        .set_archived(archived, true, revision(archived).await)
        .await
        .unwrap();
    let batch = vec![
        SessionArchiveTarget {
            session_id: batch1,
            expected_revision: revision(batch1).await,
        },
        SessionArchiveTarget {
            session_id: batch2,
            expected_revision: revision(batch2).await,
        },
    ];
    fixture
        .app
        .archive_sessions(fixture.project, batch)
        .await
        .unwrap();
    fixture
        .app
        .delete_session(deleted, revision(deleted).await)
        .await
        .unwrap();
    assert_reaped(deleted_pid);
    for pid in [archived_pid, batch1_pid, batch2_pid] {
        tokio::time::timeout(Duration::from_secs(2), async {
            while std::path::Path::new(&format!("/proc/{pid}")).exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    assert_eq!(fixture.list(shutdown).await[0]["pid"], shutdown_pid);
    fixture.app.shutdown().await.unwrap();
    assert_reaped(shutdown_pid);
}

fn assert_reaped(pid: u64) {
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "process {pid} was not reaped"
    );
}

fn context(owner: SessionId) -> ToolContext {
    ToolContext {
        session_id: owner,
        turn_id: TurnId::new(),
        part_id: PartId::new(),
        cancellation: CancellationToken::new(),
        deadline: None,
    }
}

#[tokio::test]
async fn background_returns_paths_readable_by_the_agent_after_exit() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let output = fixture
        .exec(
            owner,
            json!({
                "command": "printf 'durable-out\\n'; printf 'durable-err\\n' >&2; exit",
                "background": true,
            }),
        )
        .await;
    assert!(output.get("stdout").is_none() && output.get("stderr").is_none());
    tokio::time::timeout(Duration::from_secs(2), async {
        while !fixture.list(owner).await.as_array().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    for (field, marker) in [
        ("stdout_path", "durable-out"),
        ("stderr_path", "durable-err"),
    ] {
        let path = Path::new(output[field].as_str().unwrap());
        assert!(path.is_absolute() && path.starts_with(fixture.app.data_directory()));
        let result = fixture
            .call(owner, "read", json!({"path": path}))
            .await
            .unwrap();
        assert!(result.as_str().unwrap().contains(marker));
    }
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_scope_cancel_between_registration_and_launch_never_runs_the_shell() {
    let registry = AgentTerminalSessions::default();
    let root = SessionId::new();
    let owner = SessionId::new();
    let directory = tempfile::tempdir().unwrap();
    let registration = registry
        .reserve(
            owner,
            root,
            directory.path(),
            Arc::from(Path::new("/bin/bash")),
        )
        .unwrap();
    let done = registry.cancel_scope(root);
    assert!(process::launch(registration, directory.path()).is_err());
    assert!(wait_cleanup(done).await);
    assert!(registry.0.lock().is_empty());
}

#[tokio::test]
async fn large_stdout_and_stderr_stay_complete_on_disk_after_exit() {
    let registry = AgentTerminalSessions::default();
    let owner = SessionId::new();
    let temp = tempfile::tempdir().unwrap();
    let registration = registry
        .reserve(owner, owner, temp.path(), Arc::from(Path::new("/bin/bash")))
        .unwrap();
    let handle = registration.session.clone();
    process::launch(registration, temp.path()).unwrap();
    let pid = handle.pid.lock().unwrap();
    let ctx = context(owner);
    confirm_submission(handle.enqueue_live(&ctx, "head -c 65536 /dev/zero | tr '\\0' o; head -c 65536 /dev/zero | tr '\\0' e >&2; printf done; printf done >&2; exit\n".into()).unwrap()).await.unwrap();
    assert!(wait_cleanup(vec![handle.done.clone()]).await);
    let output = handle.preview().unwrap();
    assert!(output.truncated);
    assert_eq!(output.stdout.len(), STREAM_LIMIT);
    assert_eq!(output.stderr.len(), STREAM_LIMIT);
    assert!(output.stdout.ends_with("done") && output.stderr.ends_with("done"));
    let again = handle.preview().unwrap();
    assert!(again.stdout.is_empty() && again.stderr.is_empty() && !again.truncated);
    let paths = serde_json::to_value(&handle.logs).unwrap();
    for (field, fill) in [("stdout_path", "o"), ("stderr_path", "e")] {
        let body = std::fs::read_to_string(paths[field].as_str().unwrap()).unwrap();
        assert_eq!(body, format!("{}done", fill.repeat(65536)));
    }
    assert!(registry.list(&ctx).is_empty());
    assert_reaped(pid.into());
}

#[tokio::test]
async fn a_full_queue_rejects_new_input_and_canceled_lines_are_not_retried() {
    let registry = AgentTerminalSessions::default();
    let owner = SessionId::new();
    let temp = tempfile::tempdir().unwrap();
    let registration = registry
        .reserve(owner, owner, temp.path(), Arc::from(Path::new("/bin/bash")))
        .unwrap();
    let handle = registration.session.clone();
    let canceled = context(owner);
    let mut canceled_receipts = Vec::new();
    for _ in 0..(INPUT_QUEUE - 1) {
        canceled_receipts.push(handle.enqueue(&canceled, "printf wrong\n".into()).unwrap());
    }
    let ctx = context(owner);
    let accepted = handle
        .enqueue(&ctx, "printf accepted; exit\n".into())
        .unwrap();
    assert!(
        matches!(handle.enqueue(&ctx, "printf overflow\n".into()), Err(error) if error.to_string().contains("queue is full"))
    );
    canceled.cancellation.cancel();
    process::launch(registration, temp.path()).unwrap();
    confirm_submission(accepted).await.unwrap();
    assert!(wait_cleanup(vec![handle.done.clone()]).await);
    for canceled in canceled_receipts {
        assert!(canceled.await.is_err());
    }
    assert_eq!(handle.preview().unwrap().stdout, "accepted");
}

#[tokio::test]
async fn close_reaps_the_shell_and_terminates_ordinary_descendants_with_inherited_logs() {
    let registry = AgentTerminalSessions::default();
    let owner = SessionId::new();
    let temp = tempfile::tempdir().unwrap();
    let registration = registry
        .reserve(owner, owner, temp.path(), Arc::from(Path::new("/bin/bash")))
        .unwrap();
    let handle = registration.session.clone();
    process::launch(registration, temp.path()).unwrap();
    let pid = handle.pid.lock().unwrap();
    let receipt = handle
        .enqueue_live(&context(owner), "sleep 6 & echo $! > child.pid\n".into())
        .unwrap();
    confirm_submission(receipt).await.unwrap();
    let child = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(pid) = std::fs::read_to_string(temp.path().join("child.pid"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(wait_cleanup(registry.cancel_scope(owner)).await);
    assert_reaped(pid.into());
    assert_reaped(child.into());
}

#[tokio::test]
async fn close_and_shell_exit_each_reap_only_their_own_detached_tree() {
    use crate::terminal_process::tests::{detached_pids, DETACH};

    let registry = AgentTerminalSessions::default();
    let owner = SessionId::new();
    let launch = |directory: &Path| {
        let registration = registry
            .reserve(owner, owner, directory, Arc::from(Path::new("/bin/bash")))
            .unwrap();
        let session = registration.session.clone();
        process::launch(registration, directory).unwrap();
        session
    };
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let a = launch(first.path());
    let b = launch(second.path());
    for session in [&a, &b] {
        confirm_submission(
            session
                .enqueue_live(&context(owner), DETACH.into())
                .unwrap(),
        )
        .await
        .unwrap();
    }
    let first_pids = detached_pids(first.path()).await;
    let second_pids = detached_pids(second.path()).await;
    assert!(a.request_close(true));
    assert!(wait_cleanup(vec![a.done.clone()]).await);
    for pid in first_pids {
        assert_reaped(pid.into());
    }
    for pid in second_pids {
        assert!(Path::new(&format!("/proc/{pid}")).exists());
    }
    confirm_submission(b.enqueue_live(&context(owner), "exit 7\n".into()).unwrap())
        .await
        .unwrap();
    assert!(wait_cleanup(vec![b.done.clone()]).await);
    for pid in second_pids {
        assert_reaped(pid.into());
    }
}

#[tokio::test]
async fn delegated_terminals_use_the_child_workspace_and_stay_private() {
    let fixture = Fixture::open().await;
    let root = fixture.create_session().await;
    let key = ItemId::new();
    let task = json!({"key":key,"tool":"terminal_exec","args":{"command":"pwd"},"hold":false});
    let receipt = fixture
        .call(
            root,
            "spawn_agent",
            json!({"name":"Worker","task":task.to_string()}),
        )
        .await
        .unwrap();
    let child = &receipt["agent_id"];
    let result = fixture.model.results.lock().remove(&key).unwrap().unwrap();
    assert!(result["stdout"]
        .as_str()
        .unwrap()
        .contains(fixture.directory.to_str().unwrap()));
    assert_eq!(fixture.list(root).await, json!([]));
    let workspace = fixture
        .call(root, "list_workspaces", json!({}))
        .await
        .unwrap();
    assert_eq!(workspace[0]["workspace"], json!(fixture.project));
    let agents = fixture.call(root, "list_agents", json!({})).await.unwrap();
    assert_eq!(agents.as_array().unwrap().len(), 2);
    assert!(agents
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["agent_id"] == *child && a["relation"] == "child"));
    assert_eq!(
        fixture
            .call(
                root,
                "query_workspace_agents",
                json!({"workspace":fixture.project})
            )
            .await
            .unwrap(),
        agents
    );
    let foreign = fixture.create_session().await;
    for name in ["interrupt_agent", "wait_agent"] {
        assert!(fixture
            .call(foreign, name, json!({"target":child}))
            .await
            .is_err());
    }
    let key = ItemId::new();
    let message = json!({"key":key,"tool":"terminal_list","args":{},"hold":false});
    fixture
        .call(
            root,
            "followup_task",
            json!({"target":child,"message":message.to_string()}),
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.model.results.lock().remove(&key).unwrap().unwrap()[0]["id"],
        result["id"]
    );
    assert_eq!(
        fixture
            .call(root, "wait_agent", json!({"target":child}))
            .await
            .unwrap()["reason"],
        "idle"
    );
    let held = ItemId::new();
    let message = json!({"key":held,"tool":"terminal_list","args":{},"hold":true});
    fixture
        .issue(
            root,
            "followup_task",
            json!({"target":child,"message":message.to_string()}),
            false,
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), fixture.model.held.notified())
        .await
        .unwrap();
    let interrupted = fixture
        .call(root, "interrupt_agent", json!({"target":child}))
        .await
        .unwrap();
    assert_eq!(interrupted["reason"], "finished");
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn restricted_roles_keep_their_tool_filter_when_delegating() {
    let fixture = Fixture::open().await;
    for role in ["review", "explore"] {
        let root = fixture.create_role(role).await;
        let key = ItemId::new();
        let task = json!({"key":key,"tool":"list_agents","args":{},"hold":false});
        let parent_key = fixture
            .issue(
                root,
                "spawn_agent",
                json!({"name":"Worker","task":task.to_string()}),
                false,
            )
            .await;
        tokio::time::timeout(Duration::from_secs(5), fixture.app.drain(root))
            .await
            .unwrap()
            .unwrap();
        let seen = fixture.model.tools.lock();
        for id in [key, parent_key] {
            let tools = &seen[&id];
            assert!(tools.iter().any(|t| t == "read"));
            assert!(!tools
                .iter()
                .any(|t| t.starts_with("terminal_") || t == "edit" || t == "write"));
            assert_eq!(tools.iter().any(|t| t == "spawn_agent"), id == parent_key);
        }
    }
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn bot_grants_delegate_shell_access_and_revocation_closes_the_child_terminal() {
    let fixture = Fixture::open().await;
    let root = SessionId::new();
    let mut config = crate::BotConfiguration {
        name: "Coordinator".into(),
        model: None,
        profile: crate::BotProfile::builtin().unwrap(),
        allowed_projects: vec![fixture.project],
        enabled: true,
    };
    fixture
        .app
        .create_bot(crate::CreateBot {
            id: root,
            config: config.clone(),
        })
        .await
        .unwrap();
    let key = ItemId::new();
    let task = json!({"key":key,"tool":"terminal_exec","args":{"command":"pwd"},"hold":false});
    let args = json!({"name":"Worker","workspace":fixture.project,"task":task.to_string()});
    let parent = fixture
        .issue(root, "spawn_agent", args.clone(), false)
        .await;
    tokio::time::timeout(Duration::from_secs(10), fixture.app.drain(root))
        .await
        .unwrap()
        .unwrap();
    let names = fixture.model.tools.lock()[&parent].clone();
    assert_eq!(names.len(), 8);
    assert!(!names
        .iter()
        .any(|name| name == "bash" || name == "terminal_exec"));
    let result = fixture.model.results.lock().remove(&key).unwrap().unwrap();
    assert!(result["stdout"]
        .as_str()
        .unwrap()
        .contains(fixture.directory.to_str().unwrap()));
    let pid = result["pid"].as_u64().unwrap();
    let bot = fixture.app.bot(root).await.unwrap();
    config.allowed_projects.clear();
    fixture
        .app
        .update_bot(root, config, bot.session.session.revision)
        .await
        .unwrap();
    assert!(fixture
        .call(
            root,
            "query_workspace_agents",
            json!({"workspace":fixture.project})
        )
        .await
        .is_err());
    assert!(fixture.call(root, "spawn_agent", args).await.is_err());
    assert_reaped(pid);
    fixture.app.shutdown().await.unwrap();
}
