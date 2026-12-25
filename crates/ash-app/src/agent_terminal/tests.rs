use super::*;
use crate::{App, AppConfig, Models, SessionArchiveTarget};
use ash_core::{
    ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProjectId, ProtocolError,
    StopReason, ToolCallId,
};
use serde_json::{json, Value};
use tokio::sync::Notify;

mod ssh;

type ToolResult = Result<Value, String>;

#[derive(Default)]
struct FixtureModel {
    results: Mutex<HashMap<ItemId, ToolResult>>,
    held: Notify,
    notifications: Mutex<Vec<String>>,
    notified: Notify,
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
        if input
            .content
            .first()
            .unwrap()
            .display_text()
            .starts_with("[command_finished ")
        {
            self.notifications.lock().push(text.to_string());
            self.notified.notify_one();
            return Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text("received completion".into())),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])));
        }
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
        Self::with_mode(crate::ToolMode::Direct).await
    }

    async fn with_mode(mode: crate::ToolMode) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("workspace");
        std::fs::create_dir_all(directory.join("subdir")).unwrap();
        let model = Arc::new(FixtureModel::default());
        let app = Self::host(temp.path(), model.clone(), mode).await;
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

    async fn host(root: &Path, model: Arc<FixtureModel>, mode: crate::ToolMode) -> App {
        let models = Models::from_config(
            serde_json::from_value(json!({"providers":{"test":{
                "api_key":"test", "models":{"model":{"protocol":"openai","context_window":200000}}
            }}}))
            .unwrap(),
        )
        .unwrap()
        .with_client("test/model", model.clone())
        .unwrap();
        App::open_with_harness(
            AppConfig {
                data_dir: root.join("store"),
                ..Default::default()
            },
            Arc::new(models),
            crate::Harness::default().with_tool_mode(mode),
        )
        .await
        .unwrap()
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
        self.call(session, "exec_command", args).await.unwrap()
    }

    async fn write(&self, session: SessionId, args: Value) -> Value {
        self.call(session, "write_stdin", args).await.unwrap()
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
            json!({"cmd":"pwd; sleep 30","cwd":"subdir","yield_time_ms":250}),
        )
        .await;
    fixture
        .write(
            owner,
            json!({"session_id":shell["session_id"],"close":true}),
        )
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
            "pwd; sleep 30",
            &format!("关闭 · {}", shell["session_id"].as_str().unwrap())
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
        .exec(owner, json!({"cmd":"printf '%s\\n' \"$0\""}))
        .await;
    let context = fixture.model.launch_context.lock().take().unwrap();
    assert!(context.contains(&format!("{shell:?}")));
    assert_eq!(opened["output"], format!("{}\n", shell.display()));
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn shell_and_login_overrides_are_scoped_to_one_command() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let shell = fixture.directory.join("shell with spaces");
    std::fs::write(&shell, "#!/bin/sh\nprintf '%s|%s' \"$1\" \"$2\"\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (login, flag) in [(true, "-lc"), (false, "-c")] {
        let result = fixture
            .exec(
                owner,
                json!({
                    "shell":shell, "login":login, "cmd":"echo $HOME"
                }),
            )
            .await;
        assert_eq!(result["output"], format!("{flag}|echo $HOME"));
    }
    let error = fixture
        .call(
            owner,
            "exec_command",
            json!({
                "shell":"./shell with spaces", "cmd":"echo ignored"
            }),
        )
        .await
        .unwrap_err();
    assert!(error.contains("absolute executable path"));
    let result = fixture.exec(owner, json!({"cmd":"printf default"})).await;
    assert_eq!(result["output"], "default");
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn independent_shells_merge_streams_and_report_real_status() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let first = fixture
        .exec(
            owner,
            json!({"cmd":"cd subdir\nprintf a; printf b >&2; printf c; exit 7"}),
        )
        .await;
    assert_eq!(first["output"], "abc");
    assert_eq!(first["exit_code"], 7);
    assert!(first.get("session_id").is_none());
    let next = fixture
        .exec(owner, json!({"cmd":"pwd; read line || printf eof"}))
        .await;
    assert_eq!(
        next["output"],
        format!("{}\neof", fixture.directory.display())
    );
    let died = fixture.exec(owner, json!({"cmd":"kill -TERM $$"})).await;
    assert_eq!(died["signal"], 15);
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
            .exec(owner, json!({"cmd":"pwd; exit", "cwd":cwd}))
            .await;
        assert_eq!(started["output"], format!("{}\n", expected.display()));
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
            .call(owner, "exec_command", json!({"cmd":":", "cwd":cwd}))
            .await
            .unwrap_err();
        assert!(error.contains(message), "{error}");
    }
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn pipe_interrupt_and_final_poll_are_owner_scoped() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let other = fixture.create_session().await;
    let opened = fixture.exec(owner, json!({"cmd":"trap 'printf caught; exit 7' INT; printf ready; while :; do sleep 1; done","yield_time_ms":1})).await;
    assert_eq!(opened["output"], "ready");
    let id = &opened["session_id"];
    assert!(fixture
        .call(other, "write_stdin", json!({"session_id":id,"close":true}))
        .await
        .is_err());
    assert!(fixture
        .call(owner, "write_stdin", json!({"session_id":id,"chars":"x"}))
        .await
        .unwrap_err()
        .contains("tty=true"));
    let result = fixture
        .write(
            owner,
            json!({"session_id":id,"chars":"\u{3}","yield_time_ms":2000}),
        )
        .await;
    assert_eq!(result["exit_code"], 7, "{result}");
    assert_eq!(result["output"], "caught");
    assert!(fixture
        .call(owner, "write_stdin", json!({"session_id":id}))
        .await
        .is_err());
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn finished_sessions_keep_the_last_delta_until_collected() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let opened = fixture
        .exec(
            owner,
            json!({"cmd":"printf one; sleep .5; printf two; exit 8","yield_time_ms":250}),
        )
        .await;
    assert_eq!(opened["output"], "one");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let result = fixture
        .write(owner, json!({"session_id":opened["session_id"],"chars":""}))
        .await;
    assert_eq!(result["exit_code"], 8);
    assert_eq!(result["output"], "two");
    assert_eq!(opened["end_byte"], result["start_byte"]);
    assert_eq!(result["start_byte"], 3);
    assert_eq!(result["end_byte"], 6);
    assert_eq!(
        std::fs::read_to_string(result["output_path"].as_str().unwrap()).unwrap(),
        "onetwo"
    );
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn pty_accepts_raw_input_without_showing_alternate_screen() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let opened = fixture.exec(owner, json!({"cmd":"test -t 0 && stty -echo; printf 'wait\\033[?1049hsecret\\033[?1049l'; read -r x; printf '<%s>' \"$x\"","tty":true,"yield_time_ms":250})).await;
    assert_eq!(opened["output"], "wait");
    let id = &opened["session_id"];
    let partial = fixture
        .write(owner, json!({"session_id":id,"chars":"part"}))
        .await;
    assert_eq!(partial["status"], "running");
    let result = fixture
        .write(owner, json!({"session_id":id,"chars":" two\r"}))
        .await;
    assert_eq!(result["output"], "<part two>");
    assert_eq!(result["exit_code"], 0);
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn large_output_preserves_both_ends_and_the_full_log() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let result = fixture.exec(owner, json!({"cmd":"printf head; head -c 2097152 /dev/zero | tr '\\0' x; printf tail >&2","max_output_tokens":4})).await;
    let text = result["output"].as_str().unwrap();
    assert!(text.starts_with("head") && text.ends_with("tail"));
    assert_eq!(result["original_token_count"], 524290);
    assert_eq!(result["truncated"], true);
    assert_eq!(
        std::fs::metadata(result["output_path"].as_str().unwrap())
            .unwrap()
            .len(),
        2097160
    );
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelling_one_turn_keeps_a_terminal_that_already_took_input() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let key = fixture
        .issue(
            owner,
            "exec_command",
            json!({"cmd":"stty -echo; persist=kept; read x; printf $persist", "tty":true, "yield_time_ms":250}),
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
        .write(
            owner,
            json!({"session_id":opened["session_id"],"chars":"\n"}),
        )
        .await;
    assert_eq!(resumed["output"], "kept");
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_archive_delete_and_shutdown_reap_their_own_sessions() {
    let fixture = Fixture::open().await;
    let mut pending = Vec::new();
    for _ in 0..6 {
        let owner = fixture.create_session().await;
        let result = fixture
            .exec(owner, json!({"cmd":"sleep 30", "yield_time_ms":250}))
            .await;
        pending.push((owner, result["pid"].as_u64().unwrap()));
    }
    let [(stopped, stopped_pid), (archived, archived_pid), (batch1, batch1_pid), (batch2, batch2_pid), (deleted, deleted_pid), (_shutdown, shutdown_pid)] =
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
    assert!(Path::new(&format!("/proc/{shutdown_pid}")).exists());
    fixture.app.shutdown().await.unwrap();
    assert_reaped(shutdown_pid);
}

fn assert_reaped(pid: u64) {
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "process {pid} was not reaped"
    );
}

#[tokio::test]
async fn timeout_and_close_reap_detached_descendants() {
    use crate::terminal_process::tests::{detached_pids, DETACH};
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    for timeout in [true, false] {
        let cmd = format!("{DETACH}exec sleep 30");
        let opened = fixture.exec(owner, json!({"cmd":cmd, "timeout_ms":if timeout { 700 } else { 30000 }, "yield_time_ms":250})).await;
        let pids = detached_pids(&fixture.directory).await;
        let result = fixture
            .write(
                owner,
                json!({"session_id":opened["session_id"],"close":!timeout}),
            )
            .await;
        assert_eq!(
            result["status"],
            if timeout { "timed_out" } else { "cancelled" }
        );
        for pid in pids {
            assert_reaped(pid.into());
        }
        std::fs::remove_file(fixture.directory.join("detached.pids")).unwrap();
    }
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancel_between_reservation_and_launch_cannot_run_the_command() {
    let registry = AgentTerminalSessions::default();
    let directory = tempfile::tempdir().unwrap();
    let owner = SessionId::new();
    let reservation = registry
        .reserve(owner, owner, directory.path(), PartId::new())
        .unwrap();
    let wait = registry.cancel_scope(owner);
    let args = serde_json::from_value(json!({"cmd":"touch unwanted"})).unwrap();
    assert!(
        process::launch(reservation, Path::new("/bin/bash"), directory.path(), &args)
            .await
            .is_err()
    );
    assert!(wait_cleanup(wait).await);
    assert!(!directory.path().join("unwanted").exists());
    assert!(registry.entries.lock().is_empty());
}

#[tokio::test]
async fn delegated_terminals_use_the_child_workspace_and_stay_private() {
    let fixture = Fixture::open().await;
    let root = fixture.create_session().await;
    let key = ItemId::new();
    let task = json!({"key":key,"tool":"exec_command","args":{"cmd":"pwd; sleep 30","yield_time_ms":250},"hold":false});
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
    assert!(result["output"]
        .as_str()
        .unwrap()
        .contains(fixture.directory.to_str().unwrap()));
    assert!(fixture
        .call(
            root,
            "write_stdin",
            json!({"session_id":result["session_id"],"close":true})
        )
        .await
        .is_err());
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
    let message = json!({"key":key,"tool":"write_stdin","args":{"session_id":result["session_id"],"close":true},"hold":false});
    fixture
        .call(
            root,
            "followup_task",
            json!({"target":child,"message":message.to_string()}),
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.model.results.lock().remove(&key).unwrap().unwrap()["status"],
        "cancelled"
    );
    assert_eq!(
        fixture
            .call(root, "wait_agent", json!({"target":child}))
            .await
            .unwrap()["reason"],
        "idle"
    );
    let held = ItemId::new();
    let message = json!({"key":held,"tool":"exec_command","args":{"cmd":"pwd"},"hold":true});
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
            assert!(NAMES.iter().all(|name| tools.iter().any(|t| t == name)));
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
    let task = json!({"key":key,"tool":"exec_command","args":{"cmd":"pwd; sleep 30","yield_time_ms":250},"hold":false});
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
        .any(|name| name == "bash" || name == "exec_command"));
    let result = fixture.model.results.lock().remove(&key).unwrap().unwrap();
    assert!(result["output"]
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

#[tokio::test]
async fn concurrent_polls_collect_once_and_web_reads_do_not_consume_output() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let extension = AgentTerminalExtension::new(
        fixture.app.store.clone(),
        fixture.directory.clone(),
        fixture._temp.path(),
    );
    let registry = &extension.store.agent_terminals;
    let part = PartId::new();
    let item = ItemId::from(uuid::Uuid::from(part));
    let registration = registry
        .reserve(owner, owner, fixture._temp.path(), part)
        .unwrap();
    let session = registration.session.clone();
    let args = serde_json::from_value(
        json!({"cmd":"printf delta; while [ ! -e finish ]; do sleep .01; done; printf final"}),
    )
    .unwrap();
    process::launch(
        registration,
        Path::new("/bin/bash"),
        &fixture.directory,
        &args,
    )
    .await
    .unwrap();
    assert!(registry.context(owner).is_none());
    assert!(registry.context(SessionId::new()).is_none());
    assert!(fixture
        .app
        .command_preview(SessionId::new(), item)
        .is_none());
    let poll = || {
        extension.stdin(
            ToolContext {
                session_id: owner,
                turn_id: ash_core::TurnId::new(),
                part_id: PartId::new(),
                cancellation: CancellationToken::new(),
                deadline: None,
            },
            StdinArgs {
                session_id: session.id,
                chars: String::new(),
                yield_time_ms: None,
                max_output_tokens: None,
                wait_for: None,
                close: false,
            },
        )
    };
    assert!(poll().await.is_err());
    let marker = condition::WaitFor::Text("delta".into()).compile().unwrap();
    let matched = session.output.lock().watch(Some(marker)).unwrap();
    tokio::time::timeout(Duration::from_secs(2), matched.cancelled())
        .await
        .unwrap();
    assert_eq!(
        fixture.app.command_preview(owner, item).unwrap().output,
        "delta"
    );
    assert!(registry.context(owner).is_none());
    let first = extension
        .collect(&session, 2000, None, Some(matched))
        .await
        .unwrap();
    let first: Value = serde_json::from_str(&first.text).unwrap();
    assert_eq!(first["output"], "delta");
    assert_eq!(
        registry.context(owner).unwrap(),
        format!("{} running", session.id)
    );
    let observe = async {
        assert_eq!(
            registry.context(owner).unwrap(),
            format!("{} running; in_use", session.id)
        );
        assert_eq!(
            fixture.app.command_preview(owner, item).unwrap().output,
            "delta"
        );
        tokio::fs::write(fixture.directory.join("finish"), "")
            .await
            .unwrap();
    };
    let (one, two, ()) = tokio::join!(biased; poll(), poll(), observe);
    assert_ne!(one.is_ok(), two.is_ok());
    let result: Value = serde_json::from_str(&one.or(two).unwrap().text).unwrap();
    assert_eq!(result["output"], "final");
    assert!(registry.context(owner).is_none());
    assert!(fixture.app.command_preview(owner, item).is_none());
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_yield_in_the_middle_of_utf8_keeps_the_complete_character_for_next_poll() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let opened = fixture
        .exec(
            owner,
            json!({"cmd":"printf 'a\\xe4'; sleep .5; printf '\\xb8\\xadb'","yield_time_ms":250}),
        )
        .await;
    assert_eq!(opened["output"], "a");
    let result = fixture
        .write(owner, json!({"session_id":opened["session_id"]}))
        .await;
    assert_eq!(result["output"], "中b");
    let content = fixture
        .call(owner, "read", json!({"path":result["output_path"]}))
        .await
        .unwrap();
    assert_eq!(content, "a中b");
    fixture.app.shutdown().await.unwrap();
}

#[test]
fn owner_limit_reclaims_only_its_own_finished_commands() {
    let registry = AgentTerminalSessions::default();
    let owner = SessionId::new();
    let reserve = |id| registry.reserve(id, owner, Path::new("/unused"), PartId::new());
    let mut active: Vec<_> = (0..MAX_PER_OWNER)
        .map(|_| reserve(owner).unwrap())
        .collect();
    assert!(reserve(owner).is_err());
    let other = finish(reserve(SessionId::new()).unwrap());
    assert!(reserve(owner).is_err());
    let id = finish(active.pop().unwrap());
    let _new = reserve(owner).unwrap();
    let entries = registry.entries.lock();
    assert!(entries.contains_key(&other));
    assert!(!entries.contains_key(&id));
    assert!(active.iter().all(|r| !r.session.stop.is_cancelled()));
}

fn finish(registration: Registration) -> TerminalId {
    let session = &registration.session;
    *session.last_yield.lock() = Some(Instant::now());
    assert!(session
        .outcome
        .set(Ok(Status::Exited { exit_code: 0 }))
        .is_ok());
    session.id
}

#[test]
fn global_limit_protects_live_commands_and_pending_collectors() {
    let registry = AgentTerminalSessions::default();
    let reserve = || {
        let owner = SessionId::new();
        registry.reserve(owner, owner, Path::new("/unused"), PartId::new())
    };
    let mut active: Vec<_> = (0..MAX_SESSIONS).map(|_| reserve().unwrap()).collect();
    assert!(reserve().is_err());
    let finished = active.pop().unwrap();
    let collector = finished.session.clone();
    let id = finish(finished);
    {
        let _guard = collector.interaction.try_lock().unwrap();
        assert_eq!(
            registry.context(collector.owner).unwrap(),
            format!("{id} exited with code 0; in_use")
        );
        assert!(reserve().is_err());
    }
    assert_eq!(
        registry.context(collector.owner).unwrap(),
        format!("{id} exited with code 0; poll to collect")
    );
    drop(collector);
    let _new = reserve().unwrap();
    assert!(!registry.entries.lock().contains_key(&id));
    assert!(active.iter().all(|r| !r.session.stop.is_cancelled()));
}

#[test]
fn escaped_output_stays_valid_json_and_omitted_bytes_are_consumed() {
    let mut output = logs::Output::default();
    output.append(&vec![0; 200_000]);
    let render = |pending: logs::Pending| {
        let json = pending
            .render(
                Status::Exited { exit_code: 0 },
                Path::new("out"),
                Duration::ZERO,
                usize::MAX,
            )
            .unwrap();
        assert!(json.text.len() <= ash_agent::engine::MAX_AGENT_OUTPUT_BYTES);
        serde_json::from_str::<Value>(&json.text).unwrap()
    };
    let result = render(output.take());
    assert_eq!(result["truncated"], true);
    assert_eq!(result["original_token_count"], 50_000);
    output.append(b"new");
    let next = render(output.take());
    assert_eq!(next["output"], "new");
    assert_eq!(next["start_byte"], 200_000);
    assert_eq!(next["end_byte"], 200_003);
}

#[tokio::test]
async fn wait_for_detects_split_markers_and_only_unconsumed_output() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let opened = fixture.exec(owner, json!({
        "cmd": "stty -echo; printf 'A.'; sleep .1; printf 'ready'; read x; printf 'port=4200'; read x",
        "tty": true, "wait_for": "A.ready", "yield_time_ms": 15000
    })).await;
    assert_eq!(opened["matched"], true);
    assert_eq!(opened["status"], "running");
    assert_eq!(opened["output"], "A.ready");
    let id = &opened["session_id"];
    let second = fixture.write(owner, json!({"session_id":id,"chars":"go\n","wait_for":{"regex":"port=[0-9]{4}"},"yield_time_ms":15000})).await;
    assert_eq!(second["matched"], true);
    assert_eq!(second["output"], "port=4200");
    let last = fixture
        .write(
            owner,
            json!({"session_id":id,"chars":"\n","wait_for":"ready","yield_time_ms":3000}),
        )
        .await;
    assert_eq!(last["matched"], false);
    assert_eq!(last["exit_code"], 0);
    let bad = fixture
        .call(
            owner,
            "exec_command",
            json!({"cmd":"touch unwanted","wait_for":{"regex":"["}}),
        )
        .await;
    assert!(bad.unwrap_err().contains("invalid wait_for"));
    assert!(!fixture.directory.join("unwanted").exists());
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn requested_completion_wakes_idle_owner_once_without_consuming_output() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let opened = fixture.exec(owner, json!({
        "cmd":"printf ready; while [ ! -f release ]; do sleep .05; done; printf secret; exit 7",
        "wait_for":"ready","notify":true
    })).await;
    assert_eq!(opened["status"], "running");
    std::fs::write(fixture.directory.join("release"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(4), fixture.model.notified.notified())
        .await
        .unwrap();
    fixture.app.drain(owner).await.unwrap();
    let notices = fixture.model.notifications.lock().clone();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains(opened["session_id"].as_str().unwrap()));
    assert!(notices[0].contains("exited with code 7"));
    assert!(!notices[0].contains("secret"));
    let result = fixture
        .write(owner, json!({"session_id":opened["session_id"]}))
        .await;
    assert_eq!(result["output"], "secret");
    assert_eq!(result["exit_code"], 7);
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn notification_is_suppressed_for_immediate_exit_or_foreground_collection() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let result = fixture
        .exec(owner, json!({"cmd":"printf immediate","notify":true}))
        .await;
    assert_eq!(result["exit_code"], 0);
    let opened = fixture
        .exec(
            owner,
            json!({"cmd":"stty -echo; printf go; read x","tty":true,"wait_for":"go","notify":true}),
        )
        .await;
    let result = fixture
        .write(
            owner,
            json!({"session_id":opened["session_id"],"chars":"x\n","yield_time_ms":2000}),
        )
        .await;
    assert_eq!(result["exit_code"], 0);
    assert!(fixture.model.notifications.lock().is_empty());
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn command_log_can_be_reread_by_byte_range_after_preview_truncation() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let result = fixture
        .exec(
            owner,
            json!({"cmd":"printf '12345678中文abcdefgh'","max_output_tokens":2}),
        )
        .await;
    assert_eq!(result["truncated"], true);
    let path = &result["output_path"];
    let bytes = fixture
        .call(
            owner,
            "read",
            json!({"path":path,"start_byte":8,"end_byte":14}),
        )
        .await
        .unwrap();
    assert_eq!(bytes, "中文");
    for args in [
        json!({"path":path,"start_byte":9,"end_byte":14}),
        json!({"path":path,"start_byte":14,"end_byte":8}),
        json!({"path":path,"start_byte":8,"end_byte":14,"offset":2}),
        json!({"path":path,"start_byte":8}),
        json!({"path":path,"start_byte":0,"end_byte":51201}),
    ] {
        assert!(fixture.call(owner, "read", args).await.is_err());
    }
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn code_mode_discovers_command_result_schemas() {
    let fixture = Fixture::with_mode(crate::ToolMode::CodeModeOnly).await;
    let owner = fixture.create_session().await;
    let code = r#"
        const schema = name => ALL_TOOLS.find(t => t.name === name).output_schema
        text([schema("exec_command"), schema("write_stdin"), schema("read") === undefined])
    "#;
    let result = fixture
        .call(owner, "exec", json!({"code":code}))
        .await
        .unwrap();
    assert_eq!(result[0], result[1]);
    assert_eq!(result[2], true);
    let schema = &result[0];
    let states = schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| {
            let status = variant["properties"]["status"]["const"].as_str().unwrap();
            (status.to_owned(), variant["required"].clone())
        })
        .collect::<serde_json::Map<_, _>>();
    insta::assert_json_snapshot!(json!({
        "states": states,
        "required": schema["required"],
        "matched": schema["properties"]["matched"]["type"]
    }), @r#"
    {
      "matched": "boolean",
      "required": [
        "output",
        "output_path",
        "start_byte",
        "end_byte",
        "original_token_count",
        "truncated",
        "wall_time_seconds"
      ],
      "states": {
        "cancelled": [
          "status"
        ],
        "exited": [
          "status",
          "exit_code"
        ],
        "running": [
          "status",
          "session_id",
          "pid"
        ],
        "signaled": [
          "status",
          "signal"
        ],
        "timed_out": [
          "status"
        ]
      }
    }
    "#);
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn code_mode_calls_both_command_tools_as_structured_values() {
    let fixture = Fixture::with_mode(crate::ToolMode::CodeModeOnly).await;
    let owner = fixture.create_session().await;
    let code = r#"
        const first = await tools.exec_command({
            cmd: 'stty -echo; printf Ready; read x; printf "%s" "$x"; exit 3',
            tty: true, wait_for: 'Ready'
        })
        const last = await tools.write_stdin({session_id:first.session_id, chars:'next\n', yield_time_ms:2000})
        text([first.status, first.matched, first.output, last.exit_code, last.output])
    "#;
    let result = fixture
        .call(owner, "exec", json!({"code":code}))
        .await
        .unwrap();
    assert_eq!(result, json!(["running", true, "Ready", 3, "next"]));
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn completion_provenance_survives_restart_and_copy_without_restoring_a_command() {
    use crate::session::{HistoryCut, HistoryDirection, HistoryItem, HistoryRead};
    use crate::session_publication::{BranchScope, MessageSource};
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let result = fixture
        .exec(
            owner,
            json!({
                "cmd":"printf started; sleep .6","wait_for":"started","notify":true
            }),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(4), fixture.model.notified.notified())
        .await
        .unwrap();
    fixture.app.drain(owner).await.unwrap();
    fixture.app.shutdown().await.unwrap();
    let reopened = Fixture::host(
        fixture._temp.path(),
        fixture.model.clone(),
        crate::ToolMode::Direct,
    )
    .await;
    assert!(reopened.store.agent_terminals.context(owner).is_none());
    let copy = SessionId::new();
    reopened.copy_session(owner, copy, None).await.unwrap();
    for id in [owner, copy] {
        let branch_id = reopened
            .read_session(id)
            .await
            .unwrap()
            .session
            .selected_branch_id;
        let page = reopened
            .history(
                BranchScope {
                    session_id: id,
                    branch_id,
                },
                HistoryRead {
                    cut: HistoryCut::Head,
                    direction: HistoryDirection::Recent,
                    limit: 50,
                },
            )
            .await
            .unwrap();
        let notices: Vec<_> = page
            .items
            .iter()
            .filter_map(|item| {
                let HistoryItem::Message(message) = item else {
                    return None;
                };
                let MessageSource::CommandFinished { command_id, .. } = message.source else {
                    return None;
                };
                Some(json!(command_id))
            })
            .collect();
        assert_eq!(notices, [result["session_id"].clone()]);
    }
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn completion_during_a_model_request_queues_one_steer_on_the_same_branch() {
    use crate::session_publication::{BranchScope, InputSource};
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let key = fixture
        .issue(
            owner,
            "exec_command",
            json!({
                "cmd":"printf started; while [ ! -f release ]; do sleep .05; done",
                "wait_for":"started", "notify":true
            }),
            true,
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), fixture.model.held.notified())
        .await
        .unwrap();
    let opened = fixture.model.results.lock().remove(&key).unwrap().unwrap();
    let scope = BranchScope {
        session_id: owner,
        branch_id: fixture
            .app
            .read_session(owner)
            .await
            .unwrap()
            .session
            .selected_branch_id,
    };
    std::fs::write(fixture.directory.join("release"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(3),async {
        loop {
            let watch = fixture.app.watch_session(scope).await.unwrap();
            let snapshot = &watch.snapshot().baseline;
            if snapshot.queue.total > 0 {
                assert!(snapshot.execution_id.is_some());
                assert_eq!(snapshot.queue.total, 1);
                let entry = &snapshot.queue.entries[0];
                assert_eq!(entry.mode, ash_core::InputMode::Steer);
                assert!(matches!(entry.source, InputSource::CommandFinished { command_id } if json!(command_id)==opened["session_id"]));
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    fixture.app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unmatched_condition_yields_and_default_completion_stays_passive() {
    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let result = fixture
        .exec(
            owner,
            json!({
                "cmd":"printf 'unchanged'; sleep .5; printf late",
                "yield_time_ms":250,"wait_for":"changed."
            }),
        )
        .await;
    assert_eq!(result["matched"], false);
    assert_eq!(result["output"], "unchanged");
    let id: TerminalId = serde_json::from_value(result["session_id"].clone()).unwrap();
    let sessions = &fixture.app.store.agent_terminals;
    let done = sessions.entries.lock()[&id].done.clone();
    tokio::time::timeout(Duration::from_secs(2), done.cancelled())
        .await
        .unwrap();
    assert!(sessions
        .context(owner)
        .unwrap()
        .contains("exited with code 0"));
    let last = fixture
        .write(owner, json!({"session_id":id,"wait_for":"late"}))
        .await;
    assert_eq!(last["matched"], true);
    assert_eq!(last["output"], "late");
    assert!(fixture.model.notifications.lock().is_empty());
    fixture.app.shutdown().await.unwrap();
}
