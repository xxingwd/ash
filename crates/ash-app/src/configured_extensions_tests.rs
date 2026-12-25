//! Configured Flat host coverage with a fake provider and a read-only stdio server.
#![cfg(unix)]

use crate::{App, AppConfig, ExtensionConfiguration};
use ash_core::{ContextRecord, ContextUpdate, Input, InputMode, ItemId, SessionId};
use serde_json::{json, Value};
use std::{fs, net::Ipv4Addr, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    process::Command,
    time::timeout,
};

const CHILD: &str = "ASH_CONFIGURED_EXTENSION_TEST_CHILD";
const SKILL: &str = "configured-extension-skill";
const SKILL_RESULT: &str = "isolated skill instructions";
const MCP_TOOL: &str = "mcp_fixture__echo";
const MCP_RESULT: &str = "isolated stdio result";

const MCP_SERVER: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*)
            result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
        *'"method":"tools/list"'*)
            result='{"tools":[{"name":"echo","description":"Read-only fixture echo","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*'"name":"echo"'*)
            result='{"content":[{"type":"text","text":"isolated stdio result"}]}' ;;
        *) continue ;;
    esac
    tail=${request#*'"id":'}
    id=${tail%%[,\}]*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

#[tokio::test]
async fn configured_host_runs_and_revokes_workspace_skill_and_mcp() {
    if std::env::var_os(CHILD).is_some() {
        let home = std::env::current_dir().unwrap();
        assert_eq!(ash_core::user_agents_dir(), Some(home.join(".agents")));
        fixture(&home).await;
        return;
    }

    // Skill discovery consults HOME. Re-exec only this test without modifying
    // the parent test process or inheriting credentials and proxy settings.
    let home = tempfile::tempdir().unwrap();
    let name = format!(
        "{}::configured_host_runs_and_revokes_workspace_skill_and_mcp",
        module_path!().split_once("::").unwrap().1
    );
    let output = timeout(
        Duration::from_secs(30),
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.as_str(), "--nocapture"])
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env(CHILD, "1")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("isolated configured extensions test timed out")
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated configured extensions test failed:\n{stdout}\n{stderr}"
    );
}

async fn fixture(home: &Path) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let data = home.join("host");
    let workspace = home.join("workspace");
    let skill = workspace.join(".agents/skills").join(SKILL);
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: {SKILL}\ndescription: Isolated fixture skill\n---\n{SKILL_RESULT}\n"),
    )
    .unwrap();
    fs::write(
        data.join("model.yaml"),
        format!(
            "providers:\n  fixture:\n    base_url: http://{address}\n    api_key: fixture\n    models:\n      text:\n        protocol: openai\n"
        ),
    )
    .unwrap();
    fs::write(
        data.join("extensions.json"),
        json!({"mcp_servers": [{"name": "fixture", "command": "/bin/sh", "args": ["-c", MCP_SERVER]}]}).to_string(),
    )
    .unwrap();

    let (first_done, first_replied) = tokio::sync::oneshot::channel();
    let provider = tokio::spawn(serve_model(listener, first_done));
    let mut first_replied = Some(first_replied);
    let app = App::load(AppConfig {
        data_dir: data,
        model: Some("fixture/text".into()),
        profile: "default".into(),
        skill: None,
    })
    .await
    .unwrap();
    let project = app.create_project(workspace, None).await.unwrap();
    let scope = app
        .create_session(SessionId::new(), project.id, None)
        .await
        .unwrap();

    for prompt in [
        "use the configured extensions",
        "reply after disabling extensions",
    ] {
        if prompt.starts_with("reply") {
            let mut disabled: ExtensionConfiguration = app.extension_configuration().await.unwrap();
            disabled.disabled_skills.insert(SKILL.into());
            disabled.mcp_servers[0].enabled = false;
            app.save_extension_configuration(disabled).await.unwrap();
        }
        app.send(
            scope.branch_id,
            ItemId::new(),
            Input::user(prompt),
            InputMode::Followup,
        )
        .await
        .unwrap();
        if let Some(reply) = first_replied.take() {
            timeout(Duration::from_secs(8), reply)
                .await
                .expect("first execution did not reach its final model response")
                .unwrap();
        }
        if let Err(error) = timeout(Duration::from_secs(8), app.drain(scope.session_id))
            .await
            .unwrap()
        {
            panic!(
                "failed to drain {prompt:?}: {error:?}; runtime: {:?}",
                app.shutdown().await
            );
        }
    }
    let page = app
        .history(
            scope,
            crate::session::HistoryRead {
                cut: crate::session::HistoryCut::Head,
                direction: crate::session::HistoryDirection::Recent,
                limit: 30,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.tool_previews(), [SKILL, MCP_TOOL, MCP_TOOL]);
    use crate::session_publication::ContextChange;
    let changes = page
        .items
        .iter()
        .filter_map(|item| match item {
            crate::session::HistoryItem::Context(item) => Some(item.changes.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        changes,
        [[ContextChange::SkillsUpdated, ContextChange::McpUpdated].into()]
    );
    let requests = timeout(Duration::from_secs(3), provider)
        .await
        .expect("configured host did not complete the scripted provider exchange")
        .unwrap();
    app.shutdown().await.unwrap();

    let [first, after_skill, after_search, after_mcp, disabled] = requests.as_slice() else {
        panic!("expected five model requests");
    };
    assert!(system(first).contains(SKILL), "skill was not advertised");
    for name in [
        "read",
        "glob",
        "grep",
        "edit",
        "write",
        "webfetch",
        "skill",
        "spawn_agent",
        "followup_task",
        "list_workspaces",
        "query_workspace_agents",
        "list_agents",
        "wait_agent",
        "interrupt_agent",
        "send_message",
    ] {
        assert!(has_tool(first, name), "missing {name}");
    }
    #[cfg(target_os = "linux")]
    for name in crate::agent_terminal::NAMES {
        assert!(has_tool(first, name), "missing {name}");
    }
    for retired in ["bash", "terminal_exec", "terminal_list", "terminal_close"] {
        assert!(!has_tool(first, retired));
    }
    assert!(has_tool(first, "mcp_search") && has_tool(first, "mcp_call"));
    assert!(tool_result(after_skill, "skill-call").contains(SKILL_RESULT));
    assert!(tool_result(after_search, "search-call").contains(MCP_TOOL));
    assert!(tool_result(after_mcp, "mcp-call").contains(MCP_RESULT));
    assert_eq!(system(disabled), system(first), "keep the frozen baseline");
    for update in [
        ContextUpdate::SkillCatalog { entries: vec![] },
        ContextUpdate::McpCatalog { servers: vec![] },
    ] {
        let empty = ContextRecord::new(update).model_text;
        assert!(
            disabled["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["content"]
                        .as_str()
                        .is_some_and(|text| text.contains(&empty))
                }),
            "missing revocation: {empty}"
        );
    }
    assert!(!has_tool(disabled, "skill"));
    assert!(tool_result(disabled, "skill-call").contains(SKILL_RESULT));
    assert!(tool_result(disabled, "mcp-call").contains(MCP_RESULT));
}

async fn serve_model(
    listener: TcpListener,
    first_done: tokio::sync::oneshot::Sender<()>,
) -> Vec<Value> {
    let mut first_done = Some(first_done);
    let calls = [
        tool_call("skill-call", "skill", json!({"name": SKILL})),
        tool_call("search-call", "mcp_search", json!({"query": MCP_TOOL})),
        tool_call(
            "mcp-call",
            "mcp_call",
            json!({"name": MCP_TOOL, "arguments": {}}),
        ),
        completion(json!({"content":"extensions executed"}), "stop"),
        completion(json!({"content":"extensions disabled"}), "stop"),
    ];
    let mut requests = Vec::new();
    for response in calls {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim_end(), "POST /v1/chat/completions HTTP/1.1");
        let mut length = None;
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            let header = line.trim_end().to_ascii_lowercase();
            if header.is_empty() {
                break;
            }
            if let Some(value) = header.strip_prefix("content-length:") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let length = length.unwrap();
        assert!(length <= 1024 * 1024);
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        requests.push(serde_json::from_slice(&body).unwrap());
        let body = format!("data: {response}\n\ndata: [DONE]\n\n");
        socket.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        if requests.len() == 4 {
            first_done.take().unwrap().send(()).unwrap();
        }
    }
    requests
}

fn tool_call(id: &str, name: &str, arguments: Value) -> Value {
    completion(
        json!({"tool_calls": [{"index": 0, "id": id, "type": "function", "function": {"name": name, "arguments": arguments.to_string()}}]}),
        "tool_calls",
    )
}

fn completion(delta: Value, finish: &str) -> Value {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

fn system(request: &Value) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "system")
        .map(|message| message["content"].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn has_tool(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == name))
}

fn tool_result(request: &Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("tool result {id} is missing"))["content"]
        .to_string()
}
