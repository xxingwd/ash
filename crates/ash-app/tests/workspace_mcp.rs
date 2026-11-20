#![cfg(unix)]
use ash_agent::{AgentConfig, McpServerConfig, Profile};
use ash_app::{App, AppConfig, ExtensionConfiguration, McpExtension, Models};
use ash_core::{
    ContextUpdate, ItemId, ModelClient, ModelEvent, ModelId, ModelItem, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason, ToolCallId, TurnResult,
};
use futures::StreamExt;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::sync::Notify;

#[derive(Default)]
struct CwdModel {
    requests: Mutex<HashMap<SessionId, Vec<ModelRequest>>>,
    refreshing: bool,
    gates: Mutex<HashMap<(SessionId, usize), Arc<Notify>>>,
    started: Notify,
}
impl ModelClient for CwdModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let session = request.session_id.unwrap();
        let mut calls = self.requests.lock().unwrap();
        let requests = calls.entry(session).or_default();
        let index = requests.len();
        let event = match index {
            0 => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "mcp_search".into(),
                arguments: r#"{"query":"cwd"}"#.into(),
            },
            1 => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "mcp_call".into(),
                arguments: r#"{"name":"mcp_fixture__cwd","arguments":{}}"#.into(),
            },
            2 if self.refreshing => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "mcp_search".into(),
                arguments: r#"{"query":"cwd"}"#.into(),
            },
            3 if self.refreshing => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "mcp_call".into(),
                arguments: r#"{"name":"mcp_fixture__cwd","arguments":{}}"#.into(),
            },
            _ => ModelEvent::Text("confirmed workspace".into()),
        };
        requests.push(request);
        drop(calls);
        let gate = self.gates.lock().unwrap().get(&(session, index)).cloned();
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                futures::stream::iter([Ok(event), Ok(ModelEvent::Stop(StopReason::EndTurn))])
            })
            .flatten(),
        ))
    }
}

impl CwdModel {
    fn gate(&self, session: SessionId, index: usize) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.gates
            .lock()
            .unwrap()
            .insert((session, index), gate.clone());
        gate
    }

    async fn reached(&self, session: SessionId, index: usize) {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if self
                    .requests
                    .lock()
                    .unwrap()
                    .get(&session)
                    .is_some_and(|requests| requests.len() > index)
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

#[tokio::test]
async fn parallel_workspace_mcp_processes_use_the_same_directory_as_the_model_environment() {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(CwdModel::default());
    let models = Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/model", model.clone()).unwrap();
    let app = App::open(
        AppConfig {
            data_dir: temp.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap();
    // A real stdio server, not an Extension stub; both tools/call and its start
    // marker observe the child's actual process directory.
    let script = r#"
        pwd > starts
        while IFS= read -r request; do
            id=$(printf '%s' "$request" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
            case "$request" in
                *'"method":"initialize"'*) result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
                *'"method":"tools/list"'*) result='{"tools":[{"name":"cwd","description":"Return cwd","inputSchema":{"type":"object"}}]}' ;;
                *'"method":"tools/call"'*) result=$(printf '{"content":[{"type":"text","text":"%s"}]}' "$PWD") ;;
                *) continue ;;
            esac
            printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
        done
    "#;
    app.save_extension_configuration(ExtensionConfiguration {
        mcp_servers: vec![McpExtension {
            enabled: true,
            config: McpServerConfig {
                name: "fixture".into(),
                command: "sh".into(),
                args: vec!["-c".into(), script.into()],
                env: None,
            },
        }],
        ..Default::default()
    })
    .await
    .unwrap();
    let mut resources = Vec::new();
    for name in ["owner", "first", "second"] {
        let directory = temp.path().join(name);
        std::fs::create_dir(&directory).unwrap();
        resources.push(app.create_project(directory, None).await.unwrap());
    }
    let owner = &resources[0];
    let first = SessionId::new();
    let second = SessionId::new();
    let definition = || {
        AgentConfig::new(ModelId::new("fixture/model"), Some(Profile::parse("mcp", "---\ndescription: Explicit MCP fixture\ntools: ''\nskills: []\nmcp_servers: [fixture]\n---\nInspect the selected environment.").unwrap()), None)
    };
    for (session, resource) in [(first, &resources[1]), (second, &resources[2])] {
        app.create_session_in_workspace(session, owner.id, definition(), resource.id)
            .await
            .unwrap();
        let branch = app
            .session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id;
        app.followup(branch, ItemId::new(), "cwd".into(), None)
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(15), async {
        let (a, b) = tokio::join!(app.drain(first), app.drain(second));
        a.unwrap();
        b.unwrap();
    })
    .await
    .unwrap();
    for (session, resource) in [(first, &resources[1]), (second, &resources[2])] {
        assert_eq!(
            app.session(session).await.unwrap().last_result,
            Some(TurnResult::Stopped(StopReason::EndTurn))
        );
        assert_eq!(
            std::fs::read_to_string(resource.directory.join("starts"))
                .unwrap()
                .trim(),
            resource.directory.to_str().unwrap()
        );
        let calls = model.requests.lock().unwrap();
        let requests = &calls[&session];
        assert_eq!(requests.len(), 3);
        for request in requests {
            assert!(request.context.effective_context().iter().any(|record| matches!(&record.update, ContextUpdate::Environment { environment } if std::path::Path::new(&environment.cwd)==resource.directory)));
        }
        assert!(requests[2].context.current().unwrap().1.iter().any(|item| matches!(item.as_ref(), ModelItem::ToolCall(call) if call.name=="mcp_call" && call.arguments["name"] == "mcp_fixture__cwd" && call.result.as_ref().is_ok_and(|result| result.text == resource.directory.to_str().unwrap()))), "{:?}", requests[2].context.current());
    }
    assert!(!owner.directory.join("starts").exists());
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn active_workspace_mcp_refresh_preserves_inflight_handles_and_reuses_only_matching_resources(
) {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(CwdModel {
        refreshing: true,
        ..Default::default()
    });
    let models = Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/model", model.clone()).unwrap();
    let app = App::open(
        AppConfig {
            data_dir: temp.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap();
    // Each real process records its identity before initialization completes.
    // Call records prove which old/new process actually handled an in-flight tool.
    let script = r#"
        identity="$PWD|$WORKSPACE_FIXTURE_TOKEN|$$"
        printf '%s\n' "$identity" >> starts
        while IFS= read -r request; do
            id=$(printf '%s' "$request" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
            case "$request" in
                *'"method":"initialize"'*) result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
                *'"method":"tools/list"'*) result=$(printf '{"tools":[{"name":"cwd","description":"Return cwd %s","inputSchema":{"type":"object"}}]}' "$WORKSPACE_FIXTURE_TOKEN") ;;
                *'"method":"tools/call"'*)
                    printf '%s\n' "$identity" >> calls
                    result=$(printf '{"content":[{"type":"text","text":"%s"}]}' "$identity") ;;
                *) continue ;;
            esac
            printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
        done
    "#;
    let configuration = |token: &str| ExtensionConfiguration {
        mcp_servers: vec![McpExtension {
            enabled: true,
            config: McpServerConfig {
                name: "fixture".into(),
                command: "sh".into(),
                args: vec!["-c".into(), script.into()],
                env: Some(HashMap::from([(
                    "WORKSPACE_FIXTURE_TOKEN".into(),
                    token.into(),
                )])),
            },
        }],
        ..Default::default()
    };
    app.save_extension_configuration(configuration("before"))
        .await
        .unwrap();
    let mut resources = Vec::new();
    for name in ["owner", "first", "second"] {
        let directory = temp.path().join(name);
        std::fs::create_dir(&directory).unwrap();
        resources.push(app.create_project(directory, None).await.unwrap());
    }
    let sessions = [SessionId::new(), SessionId::new(), SessionId::new()];
    let mut old_gates = Vec::new();
    let mut final_gates = Vec::new();
    for (session, resource) in
        sessions
            .into_iter()
            .zip([&resources[1], &resources[1], &resources[2]])
    {
        old_gates.push(model.gate(session, 1));
        final_gates.push(model.gate(session, 4));
        let definition = AgentConfig::new(ModelId::new("fixture/model"), Some(Profile::parse("mcp", "---\ndescription: Refresh explicit MCP fixture\ntools: ''\nskills: []\nmcp_servers: [fixture]\n---\nInspect the selected environment before and after refresh.").unwrap()), None);
        app.create_session_in_workspace(session, resources[0].id, definition, resource.id)
            .await
            .unwrap();
        app.followup(
            app.session(session)
                .await
                .unwrap()
                .session
                .selected_branch_id,
            ItemId::new(),
            "cwd before and after config refresh".into(),
            None,
        )
        .await
        .unwrap();
    }
    for session in sessions {
        model.reached(session, 1).await;
    }
    let starts = |index: usize| {
        std::fs::read_to_string(resources[index].directory.join("starts"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let first_old = starts(1);
    let second_old = starts(2);
    assert_eq!(
        first_old.len(),
        1,
        "same-directory sessions must share one process"
    );
    assert_eq!(second_old.len(), 1);
    assert!(first_old[0].starts_with(&format!("{}|before|", resources[1].directory.display())));
    assert!(second_old[0].starts_with(&format!("{}|before|", resources[2].directory.display())));
    assert_ne!(
        first_old[0].rsplit('|').next(),
        second_old[0].rsplit('|').next()
    );
    assert!(!resources[1].directory.join("calls").exists());
    assert!(!resources[2].directory.join("calls").exists());

    app.save_extension_configuration(configuration("after"))
        .await
        .unwrap();
    old_gates[0].notify_one();
    model.reached(sessions[0], 4).await;
    // First session refreshed; both other executions still hold their old snapshots.
    let first_new = starts(1);
    assert_eq!(first_new.len(), 2);
    assert_eq!(first_new[0], first_old[0]);
    assert!(first_new[1].starts_with(&format!("{}|after|", resources[1].directory.display())));
    assert_ne!(
        first_new[0].rsplit('|').next(),
        first_new[1].rsplit('|').next()
    );
    assert_eq!(starts(2), second_old);
    assert!(!resources[2].directory.join("calls").exists());
    for session in &sessions[1..] {
        assert_eq!(model.requests.lock().unwrap()[session].len(), 2);
    }
    for gate in &old_gates[1..] {
        gate.notify_one();
    }
    for session in &sessions[1..] {
        model.reached(*session, 4).await;
    }
    assert_eq!(
        starts(1),
        first_new,
        "the refreshed same-directory connection must also be reused"
    );
    let second_new = starts(2);
    assert_eq!(second_new.len(), 2);
    assert_eq!(second_new[0], second_old[0]);
    assert!(second_new[1].starts_with(&format!("{}|after|", resources[2].directory.display())));
    assert_ne!(
        first_new[1].rsplit('|').next(),
        second_new[1].rsplit('|').next()
    );
    for (index, expected) in [
        (
            1,
            vec![
                first_new[0].clone(),
                first_new[1].clone(),
                first_new[0].clone(),
                first_new[1].clone(),
            ],
        ),
        (2, second_new.clone()),
    ] {
        let calls = std::fs::read_to_string(resources[index].directory.join("calls")).unwrap();
        assert_eq!(calls.lines().collect::<Vec<_>>(), expected);
    }
    {
        let requests = model.requests.lock().unwrap();
        for (session, index) in sessions.into_iter().zip([1, 1, 2]) {
            let requests = &requests[&session];
            assert_eq!(requests.len(), 5);
            let identities = if index == 1 { &first_new } else { &second_new };
            for (step, request) in requests.iter().enumerate() {
                let context = request.context.effective_context();
                assert!(context.iter().any(|record| matches!(&record.update,
                    ContextUpdate::Environment { environment } if std::path::Path::new(&environment.cwd) == resources[index].directory)));
                let token = if step < 2 { "before" } else { "after" };
                assert!(context.iter().any(|record| matches!(&record.update,
                    ContextUpdate::McpCatalog { servers } if servers.len() == 1 && servers[0].tools.iter().any(|tool| tool.description == format!("Return cwd {token}")))));
            }
            let outputs = requests[4]
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .filter_map(|item| match item.as_ref() {
                    ModelItem::ToolCall(call) if call.name == "mcp_call" => {
                        Some(call.result.as_ref().unwrap().text.as_str())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                outputs,
                identities.iter().map(String::as_str).collect::<Vec<_>>()
            );
        }
    }
    for gate in final_gates {
        gate.notify_one();
    }
    for session in sessions {
        tokio::time::timeout(Duration::from_secs(15), app.drain(session))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            app.session(session).await.unwrap().last_result,
            Some(TurnResult::Stopped(StopReason::EndTurn))
        );
    }
    assert!(!resources[0].directory.join("starts").exists());
    app.shutdown().await.unwrap();
}

#[derive(Default)]
struct SpawnModel(Mutex<Vec<ModelRequest>>);
impl ModelClient for SpawnModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let already_spawned = request.context.current().is_some_and(|(_, items)| {
            items.iter().any(
                |item| matches!(item.as_ref(), ModelItem::ToolCall(call) if call.name == "spawn_agent"),
            )
        });
        let event = if request.tools.iter().any(|tool| tool.name == "spawn_agent")
            && !already_spawned
        {
            ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "spawn_agent".into(),
                arguments: r#"{"name":"inspector","message":"inspect inherited workspace"}"#.into(),
            }
        } else {
            ModelEvent::Text("confirmed location".into())
        };
        self.0.lock().unwrap().push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn model_spawn_inherits_the_fixed_workspace_without_changing_product_or_authority() {
    let temp = tempfile::tempdir().unwrap();
    let model = Arc::new(SpawnModel::default());
    let models = Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/model", model.clone()).unwrap();
    let app = App::open(
        AppConfig {
            data_dir: temp.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap();
    let directory = temp.path().join("execution");
    std::fs::create_dir(&directory).unwrap();
    let owner = app.create_project(temp.path().into(), None).await.unwrap();
    let resource = app.create_project(directory, None).await.unwrap();
    let root = SessionId::new();
    let config = AgentConfig::new(ModelId::new("fixture/model"), Some(Profile::parse("coordinator", "---\ndescription: Delegate task\ntools: spawn_agent\nskills: []\nmcp_servers: []\n---\nDelegate once.").unwrap()), None);
    app.create_session_in_workspace(root, owner.id, config, resource.id)
        .await
        .unwrap();
    app.followup(
        app.session(root).await.unwrap().session.selected_branch_id,
        ItemId::new(),
        "delegate".into(),
        None,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(15), app.drain(root))
        .await
        .unwrap()
        .unwrap();
    let tree = app.sessions(None, Some(root)).await.unwrap();
    assert_eq!(tree.len(), 2);
    let child = tree
        .iter()
        .find(|view| view.session.parent_id == Some(root))
        .unwrap();
    assert_eq!(child.session.project_id, owner.id);
    assert_eq!(
        app.workspace(child.session.id).await.unwrap().id,
        resource.id
    );
    assert_eq!(
        child.last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
    {
        let calls = model.0.lock().unwrap();
        assert!(calls
            .iter()
            .any(|request| request.session_id == Some(child.session.id)));
        for request in calls.iter() {
            assert!(request.context.effective_context().iter().any(|record| matches!(&record.update, ContextUpdate::Environment { environment } if std::path::Path::new(&environment.cwd)==resource.directory)));
            if request.session_id == Some(child.session.id) {
                assert!(!request.tools.iter().any(|tool| tool.name == "spawn_agent"));
            }
        }
    }
    app.shutdown().await.unwrap();
}
