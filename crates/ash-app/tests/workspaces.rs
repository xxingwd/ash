//! Public API contract: product ownership and execution resources are independent.
use ash_agent::{AgentConfig, Profile};
use ash_app::{
    AgentProfile, App, AppConfig, CreateAgent, Harness, Models, Observed, OperationId, Project,
    Scope,
};
use ash_core::{
    AppError, AshError, ContextUpdate, ItemBody, ItemId, ModelClient, ModelEvent, ModelId,
    ModelItem, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason, ToolCallId,
    ToolProgress, TurnResult,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct RecordingModel {
    requests: Mutex<Vec<ModelRequest>>,
    workspace_tools: bool,
    holds: Mutex<HashMap<SessionId, Arc<Notify>>>,
    started: Notify,
}

impl ModelClient for RecordingModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let completed = request.context.current().is_some_and(|(_, items)| {
            items
                .iter()
                .any(|item| matches!(item.as_ref(), ModelItem::ToolCall(_)))
        });
        let events = if self.workspace_tools && !completed {
            [
                ("read", json!({"path": "marker.txt"})),
                (
                    "write",
                    json!({"path": "written.txt", "content": "written in this workspace"}),
                ),
                (
                    "bash",
                    json!({"command": "pwd; cat marker.txt; printf shell > shell.txt"}),
                ),
                ("skill", json!({"name": "workspace-fixture"})),
            ]
            .into_iter()
            .map(|(name, arguments)| ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: name.into(),
                arguments: arguments.to_string(),
            })
            .collect::<Vec<_>>()
        } else {
            vec![ModelEvent::Text("completed".into())]
        };
        let hold = request
            .session_id
            .and_then(|id| self.holds.lock().unwrap().get(&id).cloned());
        self.requests.lock().unwrap().push(request);
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(hold) = hold {
                    hold.notified().await;
                }
                futures::stream::iter(
                    events
                        .into_iter()
                        .chain([ModelEvent::Stop(StopReason::EndTurn)])
                        .map(Ok),
                )
            })
            .flatten(),
        ))
    }
}

impl RecordingModel {
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn hold(&self, session: SessionId) -> Arc<Notify> {
        let release = Arc::new(Notify::new());
        self.holds.lock().unwrap().insert(session, release.clone());
        release
    }

    async fn wait_started(&self, session: SessionId, after: usize) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if self
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .skip(after)
                    .any(|request| request.session_id == Some(session))
                {
                    break;
                }
                self.started.notified().await;
            }
        })
        .await
        .unwrap();
    }
}

fn config(data: &Path) -> AppConfig {
    AppConfig {
        data_dir: data.into(),
        ..Default::default()
    }
}

fn models(model: Arc<RecordingModel>) -> Arc<Models> {
    Arc::new(
        Models::from_config(
            serde_json::from_value(json!({
                "providers": {"fixture": {"models": {
                    "model": {"protocol": "openai", "context_window": 200000}
                }}}
            }))
            .unwrap(),
        )
        .unwrap()
        .with_client("fixture/model", model)
        .unwrap(),
    )
}

async fn open(data: &Path, model: Arc<RecordingModel>) -> App {
    App::open_with_harness(config(data), models(model), Harness::custom(vec![], vec![]))
        .await
        .unwrap()
}

fn definition(tools: &str, skills: &str) -> AgentConfig {
    AgentConfig::new(
        ModelId::new("fixture/model"),
        Some(Profile::parse("fixture", &format!(
            "---\ndescription: Workspace fixture\ntools: \"{tools}\"\nskills: [{skills}]\nmcp_servers: []\n---\nUse only the supplied fixture task."
        )).unwrap()),
        Some("Deterministic workspace integration fixture".into()),
    )
}

async fn project(app: &App, directory: &Path, name: &str) -> Project {
    let directory = directory.join(name);
    std::fs::create_dir_all(&directory).unwrap();
    app.create_project(directory, Some(name.into()))
        .await
        .unwrap()
}

async fn root(app: &App, owner: &Project, workspace: &Project) -> SessionId {
    let id = SessionId::new();
    app.create_session_in_workspace(id, owner.id, definition("", ""), workspace.id)
        .await
        .unwrap();
    id
}

async fn submit(app: &App, session: SessionId, text: &str) -> ItemId {
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let input = ItemId::new();
    app.followup(branch, input, text.into(), None)
        .await
        .unwrap();
    input
}

async fn input_state(app: &App, input: ItemId) -> ash_core::TurnState {
    let item = app.item(input).await.unwrap();
    app.turn(item.turn_id).await.unwrap().state
}

async fn drain(app: &App, root: SessionId) {
    tokio::time::timeout(Duration::from_secs(10), app.drain(root))
        .await
        .unwrap()
        .unwrap();
}

async fn source(app: &App, session: SessionId) -> ItemId {
    let input = submit(app, session, "original accepted input").await;
    drain(app, session).await;
    input
}

fn child() -> CreateAgent {
    CreateAgent {
        name: "reviewer".into(),
        input: "inspect the supplied task".into(),
        profile: Some(AgentProfile::Default),
        request_id: None,
    }
}

#[tokio::test]
async fn resource_selection_preserves_ownership_topology_and_observation_scope() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = open(&directory.path().join("data"), model).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let alternate = project(&app, directory.path(), "alternate").await;
    let parent = root(&app, &owner, &resource).await;
    let unrelated = root(&app, &resource, &resource).await;
    let source = source(&app, parent).await;
    let host = app.collaboration(parent, source).await.unwrap();
    let inherited = host.create(OperationId::new(), child()).await.unwrap();
    let explicit = host
        .create_in_workspace(OperationId::new(), child(), alternate.id)
        .await
        .unwrap();
    drain(&app, parent).await;
    assert_eq!(app.workspace(parent).await.unwrap(), resource);
    assert_eq!(app.workspace(inherited.agent_id).await.unwrap(), resource);
    assert_eq!(app.workspace(explicit.agent_id).await.unwrap(), alternate);
    for id in [inherited.agent_id, explicit.agent_id] {
        let session = app.session(id).await.unwrap().session;
        assert_eq!(session.project_id, owner.id);
        assert_eq!(session.parent_id, Some(parent));
        assert_eq!(session.root_id, parent);
    }
    let owned = app.sessions(Some(owner.id), None).await.unwrap();
    assert_eq!(owned.len(), 3);
    assert!(owned.iter().all(|view| view.session.project_id == owner.id));
    let resources = app.sessions(Some(resource.id), None).await.unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].session.id, unrelated);
    let listed = host.list().await.unwrap();
    assert_eq!(listed.len(), 3);
    assert!(!listed.iter().any(|view| view.session.id == unrelated));
    assert!(matches!(
        host.inject(
            OperationId::new(),
            unrelated,
            "not authorized by shared directory".into()
        )
        .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    let child_host = app
        .collaboration(inherited.agent_id, inherited.input_item_id)
        .await
        .unwrap();
    assert!(matches!(
        child_host
            .create_in_workspace(OperationId::new(), child(), resource.id)
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));
    assert!(matches!(
        child_host
            .inject(OperationId::new(), explicit.agent_id, "sibling".into())
            .await,
        Err(AshError::App(AppError::Forbidden))
    ));

    let mut observer = app.observer().await.unwrap();
    for (registration, project, expected) in [(1, owner.id, 3), (2, resource.id, 1)] {
        app.subscribe(
            observer.id(),
            registration,
            Scope::Project {
                project_id: project,
            },
        )
        .await
        .unwrap();
        let Observed::Snapshot {
            registration: actual,
            snapshot,
            ..
        } = observer.recv().await.unwrap()
        else {
            panic!("expected project snapshot");
        };
        assert_eq!(actual, registration);
        assert_eq!(snapshot.sessions.len(), expected);
        assert!(snapshot
            .sessions
            .iter()
            .all(|view| view.session.project_id == project));
    }
    app.release_observer(observer.id()).await.unwrap();
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn parallel_workspaces_use_one_directory_for_environment_tools_instructions_and_skills() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel {
        workspace_tools: true,
        ..Default::default()
    });
    let app = App::open_with_harness(
        config(&directory.path().join("data")),
        models(model.clone()),
        Harness::default(),
    )
    .await
    .unwrap();
    let owner = project(&app, directory.path(), "owner").await;
    let first = project(&app, directory.path(), "first").await;
    let second = project(&app, directory.path(), "second").await;
    let mut sessions = Vec::new();
    for (workspace, marker) in [
        (&first, "first-only-evidence"),
        (&second, "second-only-evidence"),
    ] {
        std::fs::write(workspace.directory.join("marker.txt"), marker).unwrap();
        std::fs::write(
            workspace.directory.join("AGENTS.md"),
            format!("Instructions {marker}"),
        )
        .unwrap();
        let skill = workspace.directory.join(".agents/skills/workspace-fixture");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: workspace-fixture\ndescription: {marker}\n---\nSkill {marker}"),
        )
        .unwrap();
        let session = SessionId::new();
        app.create_session_in_workspace(
            session,
            owner.id,
            definition("read, write, bash, skill", "workspace-fixture"),
            workspace.id,
        )
        .await
        .unwrap();
        sessions.push((session, workspace, marker));
    }
    let first_release = model.hold(sessions[0].0);
    let second_release = model.hold(sessions[1].0);
    for (session, _, _) in &sessions {
        submit(&app, *session, "read marker.txt; write written.txt; run the fixture shell command; load workspace-fixture").await;
    }
    for (session, _, _) in &sessions {
        model.wait_started(*session, 0).await;
    }
    // Both executions have reached the model before either can issue tools.
    model.holds.lock().unwrap().clear();
    first_release.notify_one();
    second_release.notify_one();
    for (session, workspace, marker) in sessions {
        drain(&app, session).await;
        assert_eq!(
            app.session(session).await.unwrap().last_result,
            Some(TurnResult::Stopped(StopReason::EndTurn))
        );
        assert_eq!(
            std::fs::read_to_string(workspace.directory.join("written.txt")).unwrap(),
            "written in this workspace"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.directory.join("shell.txt")).unwrap(),
            "shell"
        );
        let history = app.export_history(session).await.unwrap();
        let outputs = history
            .iter()
            .flat_map(|(_, items)| items)
            .filter_map(|part| match &part.body {
                ItemBody::Tool {
                    name,
                    progress:
                        ToolProgress::Finished {
                            result: Ok(output), ..
                        },
                    ..
                } => Some((name.as_str(), output.text.as_str())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        assert!(outputs["read"].contains(marker));
        assert!(outputs["bash"].contains(marker));
        assert!(outputs["bash"].contains(workspace.directory.to_str().unwrap()));
        assert!(outputs["skill"].contains(&format!("Skill {marker}")));
        assert!(outputs["skill"].contains(
            workspace
                .directory
                .join(".agents/skills/workspace-fixture")
                .to_str()
                .unwrap()
        ));
        let requests = model.requests.lock().unwrap();
        let requests = requests
            .iter()
            .filter(|request| request.session_id == Some(session))
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            let context = request.context.effective_context();
            assert!(context.iter().any(|record| matches!(&record.update,
                ContextUpdate::Environment { environment } if Path::new(&environment.cwd) == workspace.directory)));
            assert!(context.iter().any(|record| matches!(&record.update,
                ContextUpdate::Instructions { files } if files.iter().any(|file|
                    Path::new(&file.path) == workspace.directory.join("AGENTS.md") && file.body == format!("Instructions {marker}")))));
            assert!(context.iter().any(|record| matches!(&record.update,
                ContextUpdate::SkillCatalog { entries } if entries.len() == 1 && entries[0].name == "workspace-fixture" && entries[0].description == marker)));
            assert!(context.iter().all(|record| match &record.update {
                ContextUpdate::McpCatalog { servers } => servers.is_empty(),
                _ => true,
            }));
        }
    }
    assert!(!owner.directory.join("written.txt").exists());
    assert!(!owner.directory.join("shell.txt").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn reopen_and_copy_keep_resource_references_without_starting_work_or_copying_children() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(RecordingModel::default());
    let app = open(&data, model.clone()).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let parent = root(&app, &owner, &resource).await;
    let input = source(&app, parent).await;
    let receipt = app
        .collaboration(parent, input)
        .await
        .unwrap()
        .create(OperationId::new(), child())
        .await
        .unwrap();
    drain(&app, parent).await;
    let calls = model.calls();
    app.shutdown().await.unwrap();
    let app = open(&data, model.clone()).await;
    assert_eq!(app.workspace(parent).await.unwrap(), resource);
    assert_eq!(app.workspace(receipt.agent_id).await.unwrap(), resource);
    assert!(!app.session(parent).await.unwrap().dispatch_enabled);
    assert!(
        !app.session(receipt.agent_id)
            .await
            .unwrap()
            .dispatch_enabled
    );
    let copy = SessionId::new();
    app.copy_session(parent, copy).await.unwrap();
    assert_eq!(app.workspace(copy).await.unwrap(), resource);
    let copied = app.session(copy).await.unwrap();
    assert_eq!(copied.session.project_id, owner.id);
    assert_eq!(copied.session.parent_id, None);
    assert_eq!(copied.session.root_id, copy);
    assert!(!copied.dispatch_enabled);
    assert_eq!(app.sessions(None, Some(copy)).await.unwrap().len(), 1);
    drain(&app, parent).await;
    drain(&app, copy).await;
    assert_eq!(model.calls(), calls);
    submit(&app, copy, "explicitly restart the copy").await;
    drain(&app, copy).await;
    assert_eq!(model.calls(), calls + 1);
    {
        let requests = model.requests.lock().unwrap();
        assert!(requests.last().unwrap().context.effective_context().iter().any(|record| matches!(&record.update,
            ContextUpdate::Environment { environment } if Path::new(&environment.cwd) == resource.directory)));
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn create_replays_before_resolving_deleted_resources_and_rejects_rebinding() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let alternate = project(&app, directory.path(), "alternate").await;
    let bound_root = root(&app, &owner, &resource).await;
    let parent = root(&app, &owner, &owner).await;
    let source = source(&app, parent).await;
    let host = app.collaboration(parent, source).await.unwrap();
    let operation = OperationId::new();
    let receipt = host
        .create_in_workspace(operation, child(), resource.id)
        .await
        .unwrap();
    drain(&app, parent).await;
    assert_eq!(
        host.create_in_workspace(operation, child(), resource.id)
            .await
            .unwrap(),
        receipt
    );
    assert!(matches!(
        host.create_in_workspace(operation, child(), alternate.id)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    let revision = app
        .session(receipt.agent_id)
        .await
        .unwrap()
        .session
        .revision;
    app.delete_session(receipt.agent_id, revision)
        .await
        .unwrap();
    std::fs::remove_dir_all(&resource.directory).unwrap();
    app.create_session_in_workspace(bound_root, owner.id, definition("", ""), resource.id)
        .await
        .unwrap();
    assert!(matches!(
        app.create_session_in_workspace(bound_root, owner.id, definition("", ""), alternate.id)
            .await,
        Err(AshError::App(AppError::Conflict))
    ));
    assert_eq!(app.workspace(bound_root).await.unwrap(), resource);
    let calls = model.calls();
    assert_eq!(
        host.create_in_workspace(operation, child(), resource.id)
            .await
            .unwrap(),
        receipt
    );
    drain(&app, parent).await;
    assert_eq!(model.calls(), calls);
    assert!(matches!(
        app.session(receipt.agent_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(!resource.directory.exists());
    assert!(matches!(
        input_state(&app, source).await,
        ash_core::TurnState::Finished { .. }
    ));
    let revision = app.session(parent).await.unwrap().session.revision;
    app.delete_session(parent, revision).await.unwrap();
    assert!(host
        .create_in_workspace(operation, child(), resource.id)
        .await
        .is_err());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_resource_creation_leaves_neither_session_nor_committed_operation() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = open(&directory.path().join("data"), model).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let parent = root(&app, &owner, &owner).await;
    let source = source(&app, parent).await;
    let host = app.collaboration(parent, source).await.unwrap();
    let operation = OperationId::new();
    let rejected_root = SessionId::new();
    std::fs::remove_dir_all(&resource.directory).unwrap();
    assert!(app
        .create_session_in_workspace(rejected_root, owner.id, definition("", ""), resource.id)
        .await
        .is_err());
    assert!(host
        .create_in_workspace(operation, child(), resource.id)
        .await
        .is_err());
    assert_eq!(app.sessions(None, None).await.unwrap().len(), 1);
    assert!(matches!(
        app.session(rejected_root).await,
        Err(AshError::App(AppError::NotFound))
    ));
    // Failed acceptance must not reserve either identity or an operation fingerprint.
    std::fs::create_dir(&resource.directory).unwrap();
    app.create_session_with_config(rejected_root, owner.id, definition("", ""))
        .await
        .unwrap();
    assert_eq!(app.workspace(rejected_root).await.unwrap(), owner);
    let receipt = host
        .create_in_workspace(operation, child(), owner.id)
        .await
        .unwrap();
    drain(&app, parent).await;
    assert_eq!(app.workspace(receipt.agent_id).await.unwrap(), owner);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn losing_a_bound_directory_fails_preparation_without_model_calls_or_owner_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let session = root(&app, &owner, &resource).await;
    std::fs::remove_dir_all(&resource.directory).unwrap();
    assert_eq!(app.workspace(session).await.unwrap(), resource);
    let input = submit(&app, session, "must not fall back to owner").await;
    drain(&app, session).await;
    assert!(matches!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Failed(_))
    ));
    assert!(matches!(
        input_state(&app, input).await,
        ash_core::TurnState::Finished { .. }
    ));
    assert_eq!(model.calls(), 0);
    assert!(owner.directory.is_dir());
    assert!(!resource.directory.exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn stop_and_delete_follow_roots_not_shared_resource_projects_and_preserve_user_files() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    std::fs::write(resource.directory.join("user.txt"), "keep this user file").unwrap();
    let parent = root(&app, &owner, &resource).await;
    let unrelated = root(&app, &resource, &resource).await;
    let source = source(&app, parent).await;
    let receipt = app
        .collaboration(parent, source)
        .await
        .unwrap()
        .create(OperationId::new(), child())
        .await
        .unwrap();
    drain(&app, parent).await;
    let before = model.calls();
    let _parent_release = model.hold(parent);
    let unrelated_release = model.hold(unrelated);
    submit(&app, parent, "hold this owner execution").await;
    submit(&app, unrelated, "hold this unrelated resource execution").await;
    model.wait_started(parent, before).await;
    model.wait_started(unrelated, before).await;
    app.stop(parent).await.unwrap();
    drain(&app, parent).await;
    assert!(!app.session(parent).await.unwrap().dispatch_enabled);
    assert!(
        !app.session(receipt.agent_id)
            .await
            .unwrap()
            .dispatch_enabled
    );
    assert!(app
        .session(unrelated)
        .await
        .unwrap()
        .active_turn_id
        .is_some());
    let revision = app.session(parent).await.unwrap().session.revision;
    app.delete_session(parent, revision).await.unwrap();
    assert!(matches!(
        app.session(receipt.agent_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(app
        .session(unrelated)
        .await
        .unwrap()
        .active_turn_id
        .is_some());
    assert_eq!(
        std::fs::read_to_string(resource.directory.join("user.txt")).unwrap(),
        "keep this user file"
    );
    assert!(owner.directory.is_dir());
    assert_eq!(app.workspace(unrelated).await.unwrap(), resource);
    unrelated_release.notify_one();
    drain(&app, unrelated).await;
    assert_eq!(
        app.session(unrelated).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    let remaining = app
        .sessions(None, None)
        .await
        .unwrap()
        .into_iter()
        .map(|view| view.session.id)
        .collect::<HashSet<_>>();
    assert_eq!(remaining, HashSet::from([unrelated]));
    app.shutdown().await.unwrap();
}

#[test]
fn workspace_preflight_keeps_runtime_queries_responsive_when_blocking_workers_are_busy() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let model = Arc::new(RecordingModel::default());
        let app = open(&directory.path().join("data"), model).await;
        let owner = project(&app, directory.path(), "owner").await;
        let resource = project(&app, directory.path(), "resource").await;
        let parent = root(&app, &owner, &owner).await;
        let source = source(&app, parent).await;
        let host = app.collaboration(parent, source).await.unwrap();

        let (release, gate) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = entered.send(());
            let _ = gate.recv();
        });
        ready.await.unwrap();
        let root_id = SessionId::new();
        let (created, queried) = tokio::join!(
            biased;
            app.create_session_in_workspace(root_id, owner.id, definition("", ""), resource.id),
            async {
                // Poll creation first so its Prepare command precedes this query.
                let queried = tokio::time::timeout(Duration::from_secs(5), app.projects()).await;
                let _ = release.send(());
                queried
            }
        );
        blocker.await.unwrap();
        queried
            .expect("root preflight blocked the Runtime query")
            .unwrap();
        created.unwrap();
        assert_eq!(app.workspace(root_id).await.unwrap(), resource);

        let (release, gate) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = entered.send(());
            let _ = gate.recv();
        });
        ready.await.unwrap();
        let (created, queried) = tokio::join!(
            biased;
            host.create_in_workspace(OperationId::new(), child(), resource.id),
            async {
                let queried = tokio::time::timeout(Duration::from_secs(5), app.projects()).await;
                let _ = release.send(());
                queried
            }
        );
        blocker.await.unwrap();
        queried
            .expect("child preflight blocked the Runtime query")
            .unwrap();
        let receipt = created.unwrap();
        assert_eq!(app.workspace(receipt.agent_id).await.unwrap(), resource);
        drain(&app, parent).await;
        app.shutdown().await.unwrap();
    });
}

#[tokio::test]
async fn reopening_with_a_missing_workspace_preserves_history_and_requires_a_new_execution_after_repair(
) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    let model = Arc::new(RecordingModel::default());
    let app = open(&data, model.clone()).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let session = root(&app, &owner, &resource).await;
    source(&app, session).await;
    let history = app.export_history(session).await.unwrap();
    let calls = model.calls();
    let branch = app
        .session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let pending = ItemId::new();
    app.inject(branch, pending, "retained through restart".into(), None)
        .await
        .unwrap();
    app.shutdown().await.unwrap();
    let saved = directory.path().join("temporarily-unavailable");
    std::fs::rename(&resource.directory, &saved).unwrap();
    let app = open(&data, model.clone()).await;
    assert_eq!(app.workspace(session).await.unwrap(), resource);
    assert!(!app.session(session).await.unwrap().dispatch_enabled);
    assert_eq!(app.session(session).await.unwrap().queued, 1);
    for (turn, items) in &history {
        assert_eq!(&app.turn(turn.id).await.unwrap(), turn);
        for item in items {
            assert_eq!(app.item(item.id).await.unwrap().as_ref(), item);
        }
    }
    drain(&app, session).await;
    assert_eq!(
        model.calls(),
        calls,
        "reopen/read/drain cannot grant permission"
    );
    assert!(
        matches!(input_state(&app, pending).await, ash_core::TurnState::Pending { first_item } if first_item == pending)
    );

    app.resume(session).await.unwrap();
    drain(&app, session).await;
    let failure = app.session(session).await.unwrap();
    assert!(matches!(failure.last_result, Some(TurnResult::Failed(_))));
    assert!(matches!(
        input_state(&app, pending).await,
        ash_core::TurnState::Finished { .. }
    ));
    assert_eq!(
        model.calls(),
        calls,
        "missing reference must fail before model I/O"
    );
    let failed_history = app.export_history(session).await.unwrap();
    std::fs::rename(saved, &resource.directory).unwrap();
    app.resume(session).await.unwrap();
    drain(&app, session).await;
    assert_eq!(
        model.calls(),
        calls,
        "repair and Resume must not replay a terminal claim"
    );
    assert_eq!(app.export_history(session).await.unwrap(), failed_history);
    submit(&app, session, "new explicitly accepted work after repair").await;
    drain(&app, session).await;
    assert_eq!(model.calls(), calls + 1);
    {
        let requests = model.requests.lock().unwrap();
        assert!(requests.last().unwrap().context.effective_context().iter().any(|record| matches!(&record.update,
            ContextUpdate::Environment { environment } if Path::new(&environment.cwd) == resource.directory)));
    }
    for (turn, items) in &history {
        assert_eq!(&app.turn(turn.id).await.unwrap(), turn);
        for item in items {
            assert_eq!(app.item(item.id).await.unwrap().as_ref(), item);
        }
    }
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_redirect_of_the_registered_workspace_is_rejected_without_following_another_project(
) {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(RecordingModel::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let owner = project(&app, directory.path(), "owner").await;
    let resource = project(&app, directory.path(), "resource").await;
    let other = project(&app, directory.path(), "other").await;
    let session = root(&app, &owner, &resource).await;
    let saved = directory.path().join("original-resource");
    std::fs::rename(&resource.directory, &saved).unwrap();
    std::os::unix::fs::symlink(&other.directory, &resource.directory).unwrap();
    // Historical creation identity and metadata do not depend on current FS health.
    app.create_session_in_workspace(session, owner.id, definition("", ""), resource.id)
        .await
        .unwrap();
    assert_eq!(app.workspace(session).await.unwrap(), resource);
    submit(&app, session, "must not enter the redirect target").await;
    drain(&app, session).await;
    assert!(
        matches!(app.session(session).await.unwrap().last_result, Some(TurnResult::Failed(error)) if error.contains("workspace directory changed"))
    );
    assert_eq!(model.calls(), 0);
    let new_id = SessionId::new();
    assert!(matches!(
        app.create_session_in_workspace(new_id, owner.id, definition("", ""), resource.id)
            .await,
        Err(AshError::Config(_))
    ));
    assert!(matches!(
        app.session(new_id).await,
        Err(AshError::App(AppError::NotFound))
    ));
    assert!(saved.is_dir());
    assert!(other.directory.is_dir());
    app.shutdown().await.unwrap();
}

#[test]
fn a_stop_during_explicit_child_workspace_preflight_prevents_late_acceptance() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let model = Arc::new(RecordingModel::default());
        let app = open(&directory.path().join("data"), model.clone()).await;
        let owner = project(&app, directory.path(), "owner").await;
        let resource = project(&app, directory.path(), "resource").await;
        let parent = root(&app, &owner, &owner).await;
        let input = source(&app, parent).await;
        let host = app.collaboration(parent, input).await.unwrap();
        let operation = OperationId::new();
        let calls = model.calls();
        let (release, gate) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = entered.send(());
            let _ = gate.recv();
        });
        ready.await.unwrap();
        let (created, stopped) = tokio::join!(
            biased;
            host.create_in_workspace(operation, child(), resource.id),
            async {
                // Prepare precedes this ordinary query. Stop occurs before the sole
                // blocking worker can run preflight, then final admission must recheck.
                let result = tokio::time::timeout(Duration::from_secs(5), async {
                    app.projects().await.unwrap();
                    app.stop(parent).await
                }).await;
                let _ = release.send(());
                result
            }
        );
        blocker.await.unwrap();
        stopped.unwrap().unwrap();
        assert!(matches!(created, Err(AshError::App(AppError::Busy))));
        assert_eq!(app.sessions(None, Some(parent)).await.unwrap().len(), 1);
        assert!(!app.session(parent).await.unwrap().dispatch_enabled);
        drain(&app, parent).await;
        assert_eq!(model.calls(), calls);
        // The failed preflight did not commit an operation receipt. After explicit
        // Resume, the same operation can now atomically accept and run a new child.
        app.resume(parent).await.unwrap();
        let receipt = host
            .create_in_workspace(operation, child(), resource.id)
            .await
            .unwrap();
        drain(&app, parent).await;
        assert_eq!(app.workspace(receipt.agent_id).await.unwrap(), resource);
        assert_eq!(
            host.create_in_workspace(operation, child(), resource.id)
                .await
                .unwrap(),
            receipt
        );
        assert_eq!(app.sessions(None, Some(parent)).await.unwrap().len(), 2);
        app.shutdown().await.unwrap();
    });
}

#[test]
fn dropping_pending_child_workspace_preflight_leaves_the_operation_id_unused() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let app = open(&directory.path().join("data"), Arc::new(RecordingModel::default())).await;
        let owner = project(&app, directory.path(), "owner").await;
        let resource = project(&app, directory.path(), "resource").await;
        let parent = root(&app, &owner, &owner).await;
        let input = source(&app, parent).await;
        let host = app.collaboration(parent, input).await.unwrap();
        let operation = OperationId::new();

        let (release, gate) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = entered.send(());
            let _ = gate.recv();
        });
        ready.await.unwrap();
        let mut pending = Box::pin(host.create_in_workspace(operation, child(), resource.id));
        let queried = tokio::select! {
            biased;
            result = &mut pending => panic!("preflight finished while the worker was blocked: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), app.projects()) => result,
        };
        drop(pending);
        let _ = release.send(());
        blocker.await.unwrap();
        queried.unwrap().unwrap();
        assert_eq!(app.sessions(None, Some(parent)).await.unwrap().len(), 1);

        // A different workspace changes the operation fingerprint, so even a
        // receipt without a child would make this creation fail with Conflict.
        let receipt = host
            .create_in_workspace(operation, child(), owner.id)
            .await
            .unwrap();
        assert_eq!(app.workspace(receipt.agent_id).await.unwrap(), owner);
        drain(&app, parent).await;
        app.shutdown().await.unwrap();
    });
}
