use crate::{App, AppConfig, Models};
use ash_core::{
    FileChangeStatus, MessageId, MessageResult, ModelClient, ModelEvent, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

fn models(client: Arc<dyn ModelClient>) -> Arc<Models> {
    Arc::new(
        Models::from_config(
            serde_json::from_value(serde_json::json!({
                "providers": { "p": { "api_key": "test", "models": { "m": { "protocol": "openai", "context_window": 200000 } } } }
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("p/m", client)
        .unwrap(),
    )
}

async fn open(data: &std::path::Path, client: Arc<dyn ModelClient>) -> App {
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        models(client),
    )
    .await
    .unwrap()
}

async fn session(app: &App, project: &std::path::Path) -> SessionId {
    let project = app.create_project(project.into(), None).await.unwrap();
    let id = SessionId::new();
    app.create_session(id, project.id, None, None)
        .await
        .unwrap();
    id
}

async fn send(app: &App, id: SessionId, text: &str) {
    let branch = app.session(id).await.unwrap().session.selected_branch_id;
    app.send(branch, MessageId::new(), text.into(), None)
        .await
        .unwrap();
}

fn tool(name: &str, args: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ash_core::ToolCallId::new(),
        name: name.into(),
        arguments: args.to_string(),
    }
}

fn stop() -> ModelEvent {
    ModelEvent::Stop(StopReason::EndTurn)
}

fn request_text(request: &ModelRequest) -> String {
    let mut text = request.system.clone().unwrap_or_default();
    for (input, items) in request.context.history() {
        text.push_str(&input.text());
        for item in items {
            text.push_str(&format!("{item:?}"));
        }
    }
    if let Some((input, items)) = request.context.current() {
        text.push_str(&input.text());
        for item in items {
            text.push_str(&format!("{item:?}"));
        }
    }
    text
}

struct Script {
    step: AtomicUsize,
    seen: Mutex<String>,
    plan: Vec<Vec<ModelEvent>>,
}

impl ModelClient for Script {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.seen.lock().unwrap().push_str(&request_text(&request));
        let step = self.step.fetch_add(1, Ordering::SeqCst);
        let events = self
            .plan
            .get(step)
            .cloned()
            .unwrap_or_else(|| vec![ModelEvent::Text("done".into()), stop()]);
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

fn init_repo(path: &std::path::Path) {
    let git = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(path)
                .status()
                .unwrap()
                .success(),
            "git {args:?} failed"
        );
    };
    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
}

fn commit_all(path: &std::path::Path, message: &str) {
    assert!(std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(path)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(path)
        .status()
        .unwrap()
        .success());
}

async fn assistant(app: &App, id: SessionId) -> ash_core::Message {
    app.drain(id).await.unwrap();
    app.read_session(id)
        .await
        .unwrap()
        .messages
        .into_iter()
        .rev()
        .find(|message| message.role() == ash_core::Role::Assistant)
        .unwrap()
        .as_ref()
        .clone()
}

#[tokio::test]
async fn git_snapshot_keeps_net_diffs_renames_and_ignores_reverted_files() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("tracked.txt"), "alpha\n").unwrap();
    std::fs::write(project.path().join("stable.txt"), "keep\n").unwrap();
    std::fs::write(project.path().join("rename.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    std::fs::write(project.path().join(".gitignore"), "ignored.txt\n").unwrap();
    init_repo(project.path());
    commit_all(project.path(), "base");
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("outside.txt");
    let plan = vec![
        vec![
            tool(
                "write",
                serde_json::json!({"path":"tracked.txt","content":"alpha\nbeta\n"}),
            ),
            tool(
                "write",
                serde_json::json!({"path":"stable.txt","content":"changed\n"}),
            ),
            tool(
                "write",
                serde_json::json!({"path":"ignored.txt","content":"secret\n"}),
            ),
            tool(
                "write",
                serde_json::json!({"path": outside_file.display().to_string(), "content":"out\n"}),
            ),
            stop(),
        ],
        vec![
            tool(
                "edit",
                serde_json::json!({"path":"tracked.txt","edits":[{"oldText":"beta","newText":"beta\ngamma"}]}),
            ),
            stop(),
        ],
        vec![
            tool(
                "bash",
                serde_json::json!({"command":"mv rename.txt renamed.txt && printf 'one\\ntwo\\nthree\\nfour\\nfive\\n' > renamed.txt && printf 'keep\\n' > stable.txt && printf 'bash\\n' > bash-only.txt"}),
            ),
            stop(),
        ],
        vec![ModelEvent::Text("done".into()), stop()],
    ];
    let script = Arc::new(Script {
        step: AtomicUsize::new(0),
        seen: Mutex::new(String::new()),
        plan,
    });
    let app = open(data.path(), script.clone()).await;
    let id = session(&app, project.path()).await;
    send(&app, id, "change files").await;
    let message = assistant(&app, id).await;
    assert!(matches!(
        message.result(),
        Some(MessageResult::Yielded) | Some(MessageResult::Stopped(_))
    ));
    let changes = message.changes.expect("net diff");
    let paths = changes
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>();
    assert!(paths.contains(&"tracked.txt"), "{paths:?}");
    assert!(
        !paths.contains(&"stable.txt"),
        "reverted file remained: {paths:?}"
    );
    assert!(paths.contains(&"ignored.txt"), "{paths:?}");
    assert!(paths.contains(&"bash-only.txt"), "{paths:?}");
    assert!(
        paths.iter().any(|path| path.ends_with("outside.txt")),
        "{paths:?}"
    );
    let tracked = changes
        .files
        .iter()
        .find(|file| file.path == "tracked.txt")
        .unwrap();
    assert_eq!(tracked.status, FileChangeStatus::Modified);
    assert!(
        tracked.stats.lines().unwrap().0 >= 2,
        "second edit should remain in the net diff"
    );
    assert!(
        !paths.contains(&"rename.txt"),
        "rename source was recorded as a second change: {paths:?}"
    );
    let renamed = changes
        .files
        .iter()
        .find(|file| file.path == "renamed.txt")
        .unwrap();
    assert_eq!(renamed.previous_path.as_deref(), Some("rename.txt"));
    assert_eq!(renamed.status, FileChangeStatus::Modified);
    assert!(
        renamed.stats.lines().unwrap().0 < 5 && renamed.stats.lines().unwrap().1 < 4,
        "rename was split into full delete and add"
    );
    let renamed_position = changes
        .files
        .iter()
        .position(|file| file.path == "renamed.txt")
        .unwrap() as u32;
    let renamed_patch = app
        .file_change_patch(message.id, renamed_position)
        .await
        .unwrap()
        .unwrap();
    assert!(renamed_patch.contains("rename from rename.txt"));
    assert!(renamed_patch.contains("rename to renamed.txt"));
    let seen = script.seen.lock().unwrap().clone();
    assert!(!seen.contains("+17"), "{seen}");
    assert!(!seen.contains("\"changes\""));
    std::fs::write(project.path().join("tracked.txt"), "workspace now\n").unwrap();
    let position = changes
        .files
        .iter()
        .position(|file| file.path == "tracked.txt")
        .unwrap() as u32;
    let patch = app.file_change_patch(message.id, position).await.unwrap();
    assert!(patch
        .as_deref()
        .is_some_and(|text| text.contains("alpha") && !text.contains("workspace now")));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn transient_nonignored_target_is_not_recorded_after_net_revert() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_repo(project.path());
    std::fs::write(project.path().join("base.txt"), "base\n").unwrap();
    commit_all(project.path(), "base");
    let plan = vec![
        vec![
            tool(
                "bash",
                serde_json::json!({"command":"printf 'transient\\n' > transient.txt"}),
            ),
            stop(),
        ],
        vec![
            tool(
                "write",
                serde_json::json!({"path":"transient.txt","content":"edited\\n"}),
            ),
            stop(),
        ],
        vec![
            tool("bash", serde_json::json!({"command":"rm transient.txt"})),
            stop(),
        ],
        vec![ModelEvent::Text("done".into()), stop()],
    ];
    let app = open(
        data.path(),
        Arc::new(Script {
            step: AtomicUsize::new(0),
            seen: Mutex::new(String::new()),
            plan,
        }),
    )
    .await;
    let id = session(&app, project.path()).await;
    send(&app, id, "transient file").await;
    let message = assistant(&app, id).await;
    assert!(message.changes.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_git_lists_only_named_file_tools() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let script = Arc::new(Script {
        step: AtomicUsize::new(0),
        seen: Mutex::new(String::new()),
        plan: vec![
            vec![
                tool(
                    "write",
                    serde_json::json!({"path":"named.txt","content":"from write\n"}),
                ),
                tool(
                    "bash",
                    serde_json::json!({"command":"printf 'hidden\\n' > bash-only.txt"}),
                ),
                stop(),
            ],
            vec![ModelEvent::Text("done".into()), stop()],
        ],
    });
    let app = open(data.path(), script).await;
    let id = session(&app, project.path()).await;
    send(&app, id, "no git").await;
    let message = assistant(&app, id).await;
    let changes = message.changes.expect("named write");
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "named.txt");
    assert!(
        !project.path().join("bash-only.txt").exists()
            || changes
                .files
                .iter()
                .all(|file| file.path != "bash-only.txt")
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn binary_and_oversized_copies_have_no_line_counts() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let big = "x".repeat(crate::file_changes::FILE_COPY_LIMIT as usize + 1);
    let script = Arc::new(Script {
        step: AtomicUsize::new(0),
        seen: Mutex::new(String::new()),
        plan: vec![
            vec![
                tool(
                    "write",
                    serde_json::json!({"path":"bin.dat","content":"a\u{0000}b"}),
                ),
                tool(
                    "write",
                    serde_json::json!({"path":"big.txt","content": big}),
                ),
                stop(),
            ],
            vec![ModelEvent::Text("done".into()), stop()],
        ],
    });
    let app = open(data.path(), script).await;
    let id = session(&app, project.path()).await;
    send(&app, id, "special files").await;
    let message = assistant(&app, id).await;
    let changes = message.changes.expect("special files");
    let binary = changes
        .files
        .iter()
        .find(|file| file.path == "bin.dat")
        .unwrap();
    assert_eq!(binary.stats, ash_core::FileChangeStats::Binary);
    let oversized = changes
        .files
        .iter()
        .find(|file| file.path == "big.txt")
        .unwrap();
    assert_eq!(oversized.stats, ash_core::FileChangeStats::Oversized);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn git_failure_does_not_fail_the_message_or_record_changes() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("a.txt"), "base\n").unwrap();
    init_repo(project.path());
    commit_all(project.path(), "base");
    let script = Arc::new(Script {
        step: AtomicUsize::new(0),
        seen: Mutex::new(String::new()),
        plan: vec![
            vec![
                tool(
                    "write",
                    serde_json::json!({"path":"a.txt","content":"changed\n"}),
                ),
                tool(
                    "bash",
                    serde_json::json!({"command":"git config filter.fail.clean false && git config filter.fail.required true && printf '* filter=fail\\n' > .gitattributes"}),
                ),
                stop(),
            ],
            vec![ModelEvent::Text("done".into()), stop()],
        ],
    });
    let app = open(data.path(), script).await;
    let id = session(&app, project.path()).await;
    send(&app, id, "break git").await;
    let message = assistant(&app, id).await;
    assert!(message
        .result()
        .is_some_and(|result| !matches!(result, MessageResult::Failed(_))));
    assert!(message.changes.is_none());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_keeps_written_files_and_startup_does_not_backfill() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    init_repo(project.path());
    std::fs::write(project.path().join("a.txt"), "base\n").unwrap();
    commit_all(project.path(), "base");
    let script = Arc::new(Script {
        step: AtomicUsize::new(0),
        seen: Mutex::new(String::new()),
        plan: vec![vec![
            tool(
                "write",
                serde_json::json!({"path":"a.txt","content":"written\n"}),
            ),
            stop(),
        ]],
    });
    // The second model call holds so cancellation happens after the write is durable.
    struct HoldAfterWrite {
        inner: Arc<Script>,
    }
    impl ModelClient for HoldAfterWrite {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let calls = request
                .context
                .current()
                .and_then(|(_, items)| {
                    items
                        .iter()
                        .any(|item| item.tool_call().is_some())
                        .then_some(())
                })
                .is_some();
            if calls {
                return Ok(Box::pin(futures::stream::pending()));
            }
            self.inner.stream(request)
        }
    }
    let app = open(data.path(), Arc::new(HoldAfterWrite { inner: script })).await;
    let id = session(&app, project.path()).await;
    send(&app, id, "write then hold").await;
    let message_id = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let view = app.session(id).await.unwrap();
            if let Some(active) = view.active_message_id {
                if std::fs::read_to_string(project.path().join("a.txt"))
                    .ok()
                    .as_deref()
                    == Some("written\n")
                {
                    break active;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    app.cancel(id, message_id).await.unwrap();
    app.drain(id).await.unwrap();
    let message = app.message(message_id).await.unwrap();
    assert!(matches!(message.result(), Some(MessageResult::Cancelled)));
    assert!(message
        .changes
        .as_ref()
        .is_some_and(|changes| changes.files.iter().any(|file| file.path == "a.txt")));
    app.shutdown().await.unwrap();

    let interrupted = tempfile::tempdir().unwrap();
    let store = crate::storage::Store::open(interrupted.path())
        .await
        .unwrap();
    let project_row = store
        .register_project(project.path().into(), None)
        .await
        .unwrap();
    let session_id = SessionId::new();
    store
        .create_session(crate::Session {
            id: session_id,
            project_id: project_row.id,
            parent_id: None,
            root_id: session_id,
            selected_branch_id: ash_core::BranchId::new(),
            name: "s".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            updated_at: String::new(),
            created_at: crate::storage::now(),
        })
        .await
        .unwrap();
    let branch = store.session(session_id).await.unwrap().selected_branch_id;
    store
        .send(branch, MessageId::new(), "running".into(), None, None)
        .await
        .unwrap();
    let (_, running) = store
        .claim(branch, Default::default())
        .await
        .unwrap()
        .unwrap();
    std::fs::write(project.path().join("late.txt"), "after crash\n").unwrap();
    store.close().await.unwrap();
    let store = crate::storage::Store::open(interrupted.path())
        .await
        .unwrap();
    let restored = store.message(running.id).await.unwrap();
    assert_eq!(restored.result(), Some(&MessageResult::Interrupted));
    assert!(restored.changes.is_none());
    store.close().await.unwrap();
}

#[tokio::test]
async fn compaction_has_no_file_changes() {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let app = open(
        data.path(),
        Arc::new(Script {
            step: AtomicUsize::new(0),
            seen: Mutex::new(String::new()),
            plan: vec![vec![ModelEvent::Text("answer".into()), stop()]],
        }),
    )
    .await;
    let id = session(&app, project.path()).await;
    send(&app, id, "history").await;
    app.drain(id).await.unwrap();
    let view = app.session(id).await.unwrap();
    let revision = view.session.revision;
    let _ = app.compact(id, revision).await;
    app.drain(id).await.unwrap();
    let messages = app.read_session(id).await.unwrap().messages;
    let compaction = messages
        .iter()
        .find(|message| message.kind() == ash_core::MessageKind::Compaction)
        .expect("compaction message");
    assert!(compaction.changes.is_none());
    assert!(compaction.changes.is_none());
    app.shutdown().await.unwrap();
}
