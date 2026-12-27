use ash_app::{
    session::{HistoryCut, HistoryDirection, HistoryItem, HistoryRead},
    session_publication::{
        AgentFinished, BranchScope, ExecutionId, ExecutionOutcome, InputSource, Message,
        MessageSource,
    },
    App, AppConfig, BotConfiguration, BotProfile, CreateBot, Harness, MessageContentView, Models,
};
use ash_core::{
    Input, InputMode, ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProjectId,
    ProtocolError, SessionId, StopReason, ToolCallId,
};
use ash_project_management::ProjectManagement;
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

const PROJECT_TOOLS: [&str; 4] = [
    "list_projects",
    "list_project_agents",
    "create_project_agent",
    "assign_task",
];

#[derive(Clone, Debug)]
struct Call {
    name: String,
    result: Result<String, String>,
}

#[derive(Clone, Debug)]
struct Exchange {
    session: Option<SessionId>,
    input: String,
    history: Vec<String>,
    tools: Vec<String>,
    calls: Vec<Call>,
}

#[derive(Clone)]
struct Gate {
    input: String,
    started: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

impl Gate {
    async fn wait_started(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.started.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
    }

    fn release(&self) {
        self.release.add_permits(1);
    }
}

#[derive(Default)]
struct ScriptedModel {
    exchanges: Mutex<Vec<Exchange>>,
    gate: Mutex<Option<Gate>>,
}

impl ScriptedModel {
    fn gate(&self, input: impl Into<String>) -> Gate {
        let gate = Gate {
            input: input.into(),
            started: Arc::new(Semaphore::new(0)),
            release: Arc::new(Semaphore::new(0)),
        };
        *self.gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn exchanges(&self, session: SessionId) -> Vec<Exchange> {
        self.exchanges
            .lock()
            .unwrap()
            .iter()
            .filter(|exchange| exchange.session == Some(session))
            .cloned()
            .collect()
    }

    fn tools(&self, session: SessionId) -> Vec<String> {
        self.exchanges(session)
            .into_iter()
            .flat_map(|exchange| exchange.tools)
            .collect()
    }

    fn distinct_inputs(&self, session: SessionId) -> Vec<String> {
        let mut inputs: Vec<String> = Vec::new();
        for exchange in self.exchanges(session) {
            if inputs.last() != Some(&exchange.input) {
                inputs.push(exchange.input);
            }
        }
        inputs
    }

    fn last_exchange(&self, session: SessionId, input: &str) -> Exchange {
        self.exchanges(session)
            .into_iter()
            .rev()
            .find(|exchange| exchange.input == input)
            .unwrap_or_else(|| panic!("no model request for {session} with input {input:?}"))
    }

    fn last_call(&self, session: SessionId, input: &str, name: &str) -> Call {
        self.last_exchange(session, input)
            .calls
            .into_iter()
            .rev()
            .find(|call| call.name == name)
            .unwrap_or_else(|| panic!("no {name} call for {session} with input {input:?}"))
    }
}

impl ModelClient for ScriptedModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let session = request.session_id;
        let (input, parts) = request.context.current().unwrap();
        let text = input.text();
        let history = request
            .context
            .history()
            .iter()
            .map(|(input, _)| input.text())
            .collect();
        let calls: Vec<Call> = parts
            .iter()
            .filter_map(|part| part.tool_call())
            .map(|call| Call {
                name: call.name.clone(),
                result: call
                    .result
                    .as_ref()
                    .map(|output| output.text.clone())
                    .map_err(Clone::clone),
            })
            .collect();
        let tools = request.tools.iter().map(|tool| tool.name.clone()).collect();
        self.exchanges.lock().unwrap().push(Exchange {
            session,
            input: text.clone(),
            history,
            tools,
            calls: calls.clone(),
        });
        let gate = {
            let mut pending = self.gate.lock().unwrap();
            if pending.as_ref().is_some_and(|gate| gate.input == text) {
                pending.take()
            } else {
                None
            }
        };
        if let Some(gate) = gate {
            gate.started.add_permits(1);
            let release = gate.release;
            return Ok(Box::pin(
                futures::stream::once(async move {
                    release.acquire().await.unwrap().forget();
                    Ok(ModelEvent::Text("done".into()))
                })
                .chain(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])),
            ));
        }
        let script = text.strip_prefix("script:").or_else(|| {
            text.split_once('\n')
                .and_then(|(_, body)| body.strip_prefix("script:"))
        });
        let event = if let Some(script) = script {
            let steps: Vec<Value> = serde_json::from_str(script).unwrap();
            match steps.get(calls.len()) {
                Some(step) => ModelEvent::ToolCall {
                    id: ToolCallId::new(),
                    name: step["tool"].as_str().unwrap().to_owned(),
                    arguments: step["args"].to_string(),
                },
                None => ModelEvent::Text("done".into()),
            }
        } else {
            ModelEvent::Text("done".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn script(steps: &[(&str, Value)]) -> String {
    let steps: Vec<Value> = steps
        .iter()
        .map(|(tool, args)| json!({"tool": tool, "args": args}))
        .collect();
    format!("script:{}", Value::Array(steps))
}

fn agent_input(source: SessionId, text: &str) -> String {
    format!("[agent session_id={source}]\n{text}")
}

fn parse_json(call: &Call) -> Value {
    let text = call
        .result
        .as_ref()
        .unwrap_or_else(|error| panic!("tool {} failed: {error}", call.name));
    serde_json::from_str(text).unwrap()
}

fn receipt(call: &Call) -> Value {
    parse_json(call)
}

fn has_project_tools(model: &ScriptedModel, session: SessionId) -> bool {
    model
        .tools(session)
        .iter()
        .any(|name| PROJECT_TOOLS.contains(&name.as_str()))
}

fn models(client: Arc<dyn ModelClient>) -> Arc<Models> {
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
        .with_client("fixture/model", client)
        .unwrap(),
    )
}

async fn open(data: &Path, client: Arc<dyn ModelClient>, host: Harness) -> App {
    App::open_with_harness(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        models(client),
        host,
    )
    .await
    .unwrap()
}

fn directory(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn git_output(directory: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new("git")
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap()
}

fn git(directory: &Path, args: &[&str]) -> std::process::Output {
    let output = git_output(directory, args);
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn git_stdout(directory: &Path, args: &[&str]) -> String {
    String::from_utf8(git(directory, args).stdout)
        .unwrap()
        .trim()
        .to_owned()
}

fn init_git_repo(directory: &Path) {
    std::fs::create_dir_all(directory).unwrap();
    git(directory, &["init", "--quiet"]);
    std::fs::write(directory.join("tracked.txt"), "committed\n").unwrap();
    git(directory, &["add", "tracked.txt"]);
    git(
        directory,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--message=Initial",
        ],
    );
}

async fn create_bot(app: &App, name: &str, allowed: Vec<ProjectId>) -> SessionId {
    let id = SessionId::new();
    app.create_bot(CreateBot {
        id,
        config: BotConfiguration {
            name: name.into(),
            model: None,
            profile: BotProfile::builtin().unwrap(),
            allowed_projects: allowed,
            enabled: true,
        },
    })
    .await
    .unwrap();
    id
}

async fn send(app: &App, session: SessionId, input: &str) {
    let branch = app
        .read_session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    app.send(
        branch,
        ItemId::new(),
        Input::user(input),
        InputMode::Followup,
    )
    .await
    .unwrap();
    drain(app, session).await;
}

async fn drain(app: &App, session: SessionId) {
    tokio::time::timeout(Duration::from_secs(10), app.drain(session))
        .await
        .unwrap()
        .unwrap();
}

fn message_text(message: &Message) -> String {
    message
        .item
        .content
        .iter()
        .filter_map(|content| match content {
            MessageContentView::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

async fn history_entries(app: &App, session: SessionId) -> Vec<Message> {
    let branch = app
        .read_session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let page = app
        .history(
            BranchScope {
                session_id: session,
                branch_id: branch,
            },
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 50,
            },
        )
        .await
        .unwrap();
    page.items
        .into_iter()
        .filter_map(|item| match item {
            HistoryItem::Message(message) => Some(message),
            _ => None,
        })
        .collect()
}

async fn history_messages(app: &App, session: SessionId) -> Vec<String> {
    history_entries(app, session)
        .await
        .iter()
        .map(message_text)
        .collect()
}

async fn agent_finished_reports(
    app: &App,
    session: SessionId,
) -> Vec<(AgentFinished, InputMode, String)> {
    history_entries(app, session)
        .await
        .into_iter()
        .filter_map(|message| {
            let text = message_text(&message);
            match message.source {
                MessageSource::AgentFinished { report, submission } => {
                    Some((report, submission.original_mode, text))
                }
                _ => None,
            }
        })
        .collect()
}

async fn pending_agent_finished(app: &App, session: SessionId, agent: SessionId) -> bool {
    let branch = app
        .read_session(session)
        .await
        .unwrap()
        .session
        .selected_branch_id;
    let view = app
        .watch_session(BranchScope {
            session_id: session,
            branch_id: branch,
        })
        .await
        .unwrap();
    view.snapshot().baseline.queue.entries.iter().any(|entry| {
        matches!(
            entry.source,
            InputSource::AgentFinished { report } if report.session_id == agent
        )
    })
}

fn report_exchange(
    model: &ScriptedModel,
    bot: SessionId,
    agent: SessionId,
    execution: ExecutionId,
) -> Exchange {
    let label = format!(
        "[agent_finished session_id={agent} execution_id={}]",
        execution.0
    );
    model
        .exchanges(bot)
        .into_iter()
        .rev()
        .find(|exchange| exchange.input.starts_with(&label))
        .unwrap_or_else(|| panic!("no model report for {agent} execution {}", execution.0))
}

fn assert_report_input(
    input: &str,
    agent: SessionId,
    execution: ExecutionId,
    input_id: ItemId,
    completion: &str,
) {
    let (label, body) = input
        .split_once('\n')
        .unwrap_or_else(|| panic!("report input has no body: {input:?}"));
    assert_eq!(
        label,
        format!(
            "[agent_finished session_id={agent} execution_id={}]",
            execution.0
        )
    );
    assert!(
        body.contains(&format!("input_id={input_id}")),
        "report body missing input_id={input_id}: {body:?}"
    );
    assert!(
        body.contains(completion),
        "report body missing completion text {completion:?}: {body:?}"
    );
}

async fn create_project_agent(
    app: &App,
    model: &ScriptedModel,
    bot: SessionId,
    project: ProjectId,
    name: &str,
    task: &str,
) -> (SessionId, ItemId) {
    let input = script(&[(
        "create_project_agent",
        json!({"project_id": project, "name": name, "task": task}),
    )]);
    send(app, bot, &input).await;
    let receipt = receipt(&model.last_call(bot, &input, "create_project_agent"));
    let agent: SessionId = serde_json::from_value(receipt["agent_id"].clone()).unwrap();
    let item: ItemId = serde_json::from_value(receipt["input_id"].clone()).unwrap();
    drain(app, agent).await;
    drain(app, bot).await;
    (agent, item)
}

async fn open_project_bot(dir: &Path, model: Arc<ScriptedModel>) -> (App, ProjectId, SessionId) {
    let app = open(
        &dir.join("data"),
        model,
        Harness::default().plugin(ProjectManagement),
    )
    .await;
    let project = app
        .create_project(directory(dir, "business"), Some("Business".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![project.id]).await;
    (app, project.id, bot)
}

async fn revoke_projects(app: &App, bot: SessionId) {
    let view = app.bot(bot).await.unwrap();
    let mut config = view.configuration;
    config.allowed_projects.clear();
    app.update_bot(bot, config, view.session.session.revision)
        .await
        .unwrap();
}

#[tokio::test]
async fn plugin_is_explicit_and_only_exposed_to_bot_roots() {
    for with_plugin in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::new(ScriptedModel::default());
        let host = if with_plugin {
            Harness::default().plugin(ProjectManagement)
        } else {
            Harness::default()
        };
        let app = open(&dir.path().join("data"), model.clone(), host).await;
        let project = app
            .create_project(directory(dir.path(), "business"), Some("Business".into()))
            .await
            .unwrap();

        let ordinary = SessionId::new();
        app.create_session(ordinary, project.id, None)
            .await
            .unwrap();
        send(&app, ordinary, "probe").await;
        assert!(
            !has_project_tools(&model, ordinary),
            "ordinary sessions must never receive project tools"
        );

        let bot = create_bot(&app, "Coordinator", vec![project.id]).await;
        send(&app, bot, "probe").await;
        assert_eq!(
            has_project_tools(&model, bot),
            with_plugin,
            "Bot root tool visibility with_plugin={with_plugin}"
        );
        if with_plugin {
            let tools = model.tools(bot);
            for name in PROJECT_TOOLS {
                assert!(tools.iter().any(|tool| tool == name), "missing tool {name}");
            }
            let view = app.bot(bot).await.unwrap();
            for name in PROJECT_TOOLS {
                assert!(
                    view.configuration
                        .profile
                        .tools
                        .iter()
                        .any(|tool| tool == name),
                    "Bot profile missing {name}"
                );
            }
            let spawn = script(&[(
                "spawn_agent",
                json!({"name": "child", "task": "child work"}),
            )]);
            send(&app, bot, &spawn).await;
            let child: SessionId = serde_json::from_value(
                parse_json(&model.last_call(bot, &spawn, "spawn_agent"))["agent_id"].clone(),
            )
            .unwrap();
            assert!(
                !has_project_tools(&model, child),
                "Bot children must not receive project tools"
            );
        }
        app.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn bot_creates_independent_project_session_and_assigns_followups() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let app = open(
        &dir.path().join("data"),
        model.clone(),
        Harness::default().plugin(ProjectManagement),
    )
    .await;
    let project = app
        .create_project(directory(dir.path(), "business"), Some("Business".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![project.id]).await;

    let (agent, first_input) = create_project_agent(
        &app,
        &model,
        bot,
        project.id,
        "Project Worker",
        "initial task",
    )
    .await;
    assert_ne!(agent, bot);
    let session = app.read_session(agent).await.unwrap();
    assert_eq!(session.session.project_id, project.id);
    assert_eq!(session.session.parent_id, None);
    assert_eq!(session.session.root_id, agent);
    assert_eq!(session.session.name, "Project Worker");
    assert_eq!(app.workspace(agent).await.unwrap().id, project.id);
    let initial_model_input = agent_input(bot, "initial task");
    assert_eq!(
        model.distinct_inputs(agent),
        std::slice::from_ref(&initial_model_input)
    );
    assert!(
        !has_project_tools(&model, agent),
        "independent project roots must not receive Bot-only tools"
    );

    let list_input = script(&[("list_project_agents", json!({"project_id": project.id}))]);
    send(&app, bot, &list_input).await;
    let agents = parse_json(&model.last_call(bot, &list_input, "list_project_agents"));
    let rows = agents.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["agent_id"], json!(agent));
    assert_eq!(rows[0]["name"], "Project Worker");
    assert_eq!(rows[0]["queued"], 0);
    assert_eq!(rows[0]["status"], "idle");

    let assign_input = script(&[(
        "assign_task",
        json!({"agent_id": agent, "message": "second task"}),
    )]);
    send(&app, bot, &assign_input).await;
    let assigned = receipt(&model.last_call(bot, &assign_input, "assign_task"));
    let second_input: ItemId = serde_json::from_value(assigned["input_id"].clone()).unwrap();
    assert_eq!(assigned["agent_id"], json!(agent));
    assert_ne!(second_input, first_input);
    drain(&app, agent).await;
    drain(&app, bot).await;
    let second_model_input = agent_input(bot, "second task");
    assert_eq!(
        model.distinct_inputs(agent),
        [initial_model_input, second_model_input.clone()]
    );
    let followup = model.last_exchange(agent, &second_model_input);
    assert!(
        followup
            .history
            .iter()
            .any(|text| text.contains("initial task")),
        "follow-up must continue the same session: {:?}",
        followup.history
    );
    let history = history_messages(&app, agent).await;
    assert!(history.iter().any(|text| text == "initial task"));
    assert!(history.iter().any(|text| text == "second task"));

    let projects_input = script(&[("list_projects", json!({}))]);
    send(&app, bot, &projects_input).await;
    assert_eq!(
        parse_json(&model.last_call(bot, &projects_input, "list_projects")),
        json!([{"project_id": project.id, "name": "Business"}])
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_tools_reject_unauthorized_projects_and_unmanaged_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let app = open(
        &dir.path().join("data"),
        model.clone(),
        Harness::default().plugin(ProjectManagement),
    )
    .await;
    let allowed = app
        .create_project(directory(dir.path(), "allowed"), Some("Allowed".into()))
        .await
        .unwrap();
    let secret = app
        .create_project(directory(dir.path(), "secret"), Some("Secret".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![allowed.id]).await;
    let workspace = app.bot(bot).await.unwrap().workspace.id;
    let empty_bot = create_bot(&app, "Empty", vec![]).await;

    let foreign = SessionId::new();
    app.create_session(foreign, allowed.id, None).await.unwrap();

    let list = script(&[("list_projects", json!({}))]);
    send(&app, bot, &list).await;
    assert_eq!(
        parse_json(&model.last_call(bot, &list, "list_projects")),
        json!([{"project_id": allowed.id, "name": "Allowed"}])
    );

    let empty_list = script(&[("list_projects", json!({}))]);
    send(&app, empty_bot, &empty_list).await;
    assert_eq!(
        parse_json(&model.last_call(empty_bot, &empty_list, "list_projects")),
        json!([])
    );

    for (tool, args) in [
        ("list_project_agents", json!({"project_id": secret.id})),
        (
            "create_project_agent",
            json!({"project_id": secret.id, "name": "Bad", "task": "nope"}),
        ),
        ("list_project_agents", json!({"project_id": workspace})),
        (
            "create_project_agent",
            json!({"project_id": workspace, "name": "Bad", "task": "nope"}),
        ),
    ] {
        let input = script(&[(tool, args)]);
        send(&app, bot, &input).await;
        assert_eq!(
            model.last_call(bot, &input, tool).result,
            Err("forbidden".into()),
            "{tool} must reject an unauthorized project"
        );
    }

    let denied = script(&[("list_project_agents", json!({"project_id": allowed.id}))]);
    send(&app, empty_bot, &denied).await;
    assert_eq!(
        model
            .last_call(empty_bot, &denied, "list_project_agents")
            .result,
        Err("forbidden".into())
    );

    let assign_foreign = script(&[(
        "assign_task",
        json!({"agent_id": foreign, "message": "hello"}),
    )]);
    send(&app, bot, &assign_foreign).await;
    assert_eq!(
        model.last_call(bot, &assign_foreign, "assign_task").result,
        Err("forbidden".into())
    );

    let (owned, _) = create_project_agent(&app, &model, bot, allowed.id, "Owned", "work").await;
    let other_bot = create_bot(&app, "Other", vec![allowed.id]).await;
    let other_list = script(&[("list_project_agents", json!({"project_id": allowed.id}))]);
    send(&app, other_bot, &other_list).await;
    assert_eq!(
        parse_json(&model.last_call(other_bot, &other_list, "list_project_agents")),
        json!([])
    );
    let steal = script(&[(
        "assign_task",
        json!({"agent_id": owned, "message": "take over"}),
    )]);
    send(&app, other_bot, &steal).await;
    assert_eq!(
        model.last_call(other_bot, &steal, "assign_task").result,
        Err("forbidden".into())
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn revoking_grant_blocks_bot_but_preserves_project_session() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let app = open(
        &dir.path().join("data"),
        model.clone(),
        Harness::default().plugin(ProjectManagement),
    )
    .await;
    let project = app
        .create_project(directory(dir.path(), "business"), Some("Business".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![project.id]).await;
    let (agent, _) =
        create_project_agent(&app, &model, bot, project.id, "Worker", "initial task").await;

    revoke_projects(&app, bot).await;

    let assign = script(&[(
        "assign_task",
        json!({"agent_id": agent, "message": "after revoke"}),
    )]);
    send(&app, bot, &assign).await;
    assert_eq!(
        model.last_call(bot, &assign, "assign_task").result,
        Err("forbidden".into())
    );
    let list = script(&[("list_projects", json!({}))]);
    send(&app, bot, &list).await;
    assert_eq!(
        parse_json(&model.last_call(bot, &list, "list_projects")),
        json!([])
    );

    let session = app.read_session(agent).await.unwrap();
    assert_eq!(session.session.project_id, project.id);
    assert_eq!(app.workspace(agent).await.unwrap().id, project.id);
    send(&app, agent, "direct follow-up").await;
    let history = history_messages(&app, agent).await;
    assert!(history.iter().any(|text| text == "initial task"));
    assert!(history.iter().any(|text| text == "direct follow-up"));
    assert_eq!(
        model.distinct_inputs(agent),
        [agent_input(bot, "initial task"), "direct follow-up".into()]
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn deleting_bot_preserves_project_session_and_releases_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let model = Arc::new(ScriptedModel::default());
    let app = open(
        &data,
        model.clone(),
        Harness::default().plugin(ProjectManagement),
    )
    .await;
    let project = app
        .create_project(directory(dir.path(), "business"), Some("Business".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![project.id]).await;
    let (agent, _) =
        create_project_agent(&app, &model, bot, project.id, "Worker", "initial task").await;

    tokio::time::timeout(Duration::from_secs(5), app.stop(bot))
        .await
        .unwrap()
        .unwrap();
    let view = app.bot(bot).await.unwrap();
    app.delete_bot(bot, view.session.session.revision)
        .await
        .unwrap();
    assert!(app.bot(bot).await.is_err());

    let session = app.read_session(agent).await.unwrap();
    assert_eq!(session.session.project_id, project.id);
    assert_eq!(session.session.root_id, agent);
    assert_eq!(app.workspace(agent).await.unwrap().id, project.id);
    let history = history_messages(&app, agent).await;
    assert!(history.iter().any(|text| text == "initial task"));

    send(&app, agent, "after delete").await;
    let history = history_messages(&app, agent).await;
    assert!(history.iter().any(|text| text == "after delete"));

    let replacement = create_bot(&app, "Replacement", vec![project.id]).await;
    let list = script(&[("list_project_agents", json!({"project_id": project.id}))]);
    send(&app, replacement, &list).await;
    assert_eq!(
        parse_json(&model.last_call(replacement, &list, "list_project_agents")),
        json!([])
    );
    let steal = script(&[(
        "assign_task",
        json!({"agent_id": agent, "message": "take over"}),
    )]);
    send(&app, replacement, &steal).await;
    assert_eq!(
        model.last_call(replacement, &steal, "assign_task").result,
        Err("forbidden".into())
    );
    app.shutdown().await.unwrap();

    let reopened = open(
        &data,
        model.clone(),
        Harness::default().plugin(ProjectManagement),
    )
    .await;
    let session = reopened.read_session(agent).await.unwrap();
    assert_eq!(session.session.project_id, project.id);
    let history = history_messages(&reopened, agent).await;
    assert!(history.iter().any(|text| text == "initial task"));
    assert!(history.iter().any(|text| text == "after delete"));
    reopened.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_agent_completions_report_to_dispatching_bot() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let (app, project, bot) = open_project_bot(dir.path(), model.clone()).await;

    let (agent, first_input) =
        create_project_agent(&app, &model, bot, project, "Worker", "initial task").await;
    let reports = agent_finished_reports(&app, bot).await;
    assert_eq!(reports.len(), 1);
    let (first_report, first_mode, first_text) = &reports[0];
    assert_eq!(first_report.session_id, agent);
    assert_eq!(first_report.result, ExecutionOutcome::Done);
    assert_eq!(*first_mode, InputMode::Followup);
    assert!(first_text.contains(&format!("input_id={first_input}")));
    assert!(first_text.contains("done"));
    let exchange = report_exchange(&model, bot, agent, first_report.execution_id);
    assert_report_input(
        &exchange.input,
        agent,
        first_report.execution_id,
        first_input,
        "done",
    );

    let assign_input = script(&[(
        "assign_task",
        json!({"agent_id": agent, "message": "second task"}),
    )]);
    send(&app, bot, &assign_input).await;
    let assigned = receipt(&model.last_call(bot, &assign_input, "assign_task"));
    let second_input: ItemId = serde_json::from_value(assigned["input_id"].clone()).unwrap();
    assert_eq!(assigned["agent_id"], json!(agent));
    drain(&app, agent).await;
    drain(&app, bot).await;

    let reports = agent_finished_reports(&app, bot).await;
    assert_eq!(reports.len(), 2);
    let (second_report, second_mode, second_text) = &reports[1];
    assert_eq!(second_report.session_id, agent);
    assert_eq!(second_report.result, ExecutionOutcome::Done);
    assert_eq!(*second_mode, InputMode::Followup);
    assert!(second_text.contains(&format!("input_id={second_input}")));
    assert!(second_text.contains("done"));
    assert_ne!(second_report.execution_id, first_report.execution_id);
    let exchange = report_exchange(&model, bot, agent, second_report.execution_id);
    assert_report_input(
        &exchange.input,
        agent,
        second_report.execution_id,
        second_input,
        "done",
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn ordinary_user_message_to_project_agent_does_not_report() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let (app, project, bot) = open_project_bot(dir.path(), model.clone()).await;
    let (agent, _) =
        create_project_agent(&app, &model, bot, project, "Worker", "initial task").await;
    assert_eq!(agent_finished_reports(&app, bot).await.len(), 1);
    let bot_exchanges = model.exchanges(bot).len();

    send(&app, agent, "direct user message").await;
    drain(&app, bot).await;

    assert_eq!(agent_finished_reports(&app, bot).await.len(), 1);
    assert!(!pending_agent_finished(&app, bot, agent).await);
    assert_eq!(model.exchanges(bot).len(), bot_exchanges);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn revoking_grant_while_created_task_runs_suppresses_report() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let (app, project, bot) = open_project_bot(dir.path(), model.clone()).await;
    let gate = model.gate(agent_input(bot, "blocked task"));
    let create_input = script(&[(
        "create_project_agent",
        json!({"project_id": project, "name": "Worker", "task": "blocked task"}),
    )]);
    send(&app, bot, &create_input).await;
    let receipt = receipt(&model.last_call(bot, &create_input, "create_project_agent"));
    let agent: SessionId = serde_json::from_value(receipt["agent_id"].clone()).unwrap();

    gate.wait_started().await;
    revoke_projects(&app, bot).await;
    gate.release();
    drain(&app, agent).await;
    drain(&app, bot).await;

    let history = history_messages(&app, agent).await;
    assert!(history.iter().any(|text| text == "blocked task"));
    assert!(agent_finished_reports(&app, bot).await.is_empty());
    assert!(!pending_agent_finished(&app, bot, agent).await);
    assert!(!model.exchanges(bot).iter().any(|exchange| {
        exchange
            .input
            .starts_with(&format!("[agent_finished session_id={agent} "))
    }));
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn revoking_grant_while_assigned_task_runs_suppresses_report() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedModel::default());
    let (app, project, bot) = open_project_bot(dir.path(), model.clone()).await;
    let (agent, _) =
        create_project_agent(&app, &model, bot, project, "Worker", "initial task").await;
    assert_eq!(agent_finished_reports(&app, bot).await.len(), 1);

    let gate = model.gate(agent_input(bot, "blocked task"));
    let assign_input = script(&[(
        "assign_task",
        json!({"agent_id": agent, "message": "blocked task"}),
    )]);
    send(&app, bot, &assign_input).await;
    let bot_exchanges = model.exchanges(bot).len();

    gate.wait_started().await;
    revoke_projects(&app, bot).await;
    gate.release();
    drain(&app, agent).await;
    drain(&app, bot).await;

    let history = history_messages(&app, agent).await;
    assert!(history.iter().any(|text| text == "blocked task"));
    assert_eq!(agent_finished_reports(&app, bot).await.len(), 1);
    assert!(!pending_agent_finished(&app, bot, agent).await);
    assert_eq!(model.exchanges(bot).len(), bot_exchanges);
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_agent_new_branch_binds_worktree_and_dispatches_assignments_there() {
    let dir = tempfile::tempdir().unwrap();
    let repo = directory(dir.path(), "repo");
    init_git_repo(&repo);
    let original_head = git_stdout(&repo, &["rev-parse", "HEAD"]);
    let original_branch = git_stdout(&repo, &["symbolic-ref", "--short", "HEAD"]);
    std::fs::write(repo.join("uncommitted.txt"), "local\n").unwrap();

    let data = dir.path().join("data");
    let model = Arc::new(ScriptedModel::default());
    let app = open(
        &data,
        model.clone(),
        Harness::default()
            .plugin(ash_worktree::GitWorktree)
            .plugin(ProjectManagement),
    )
    .await;
    let project = app
        .create_project(repo.clone(), Some("Repo".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![project.id]).await;

    let initial_task = script(&[(
        "write",
        json!({"path": "initial.txt", "content": "initial"}),
    )]);
    let create_input = script(&[(
        "create_project_agent",
        json!({
            "project_id": project.id,
            "name": "Worker",
            "task": initial_task,
            "git_branch": {"kind": "new", "name": "feature/agent"},
        }),
    )]);
    send(&app, bot, &create_input).await;
    let receipt = receipt(&model.last_call(bot, &create_input, "create_project_agent"));
    let agent: SessionId = serde_json::from_value(receipt["agent_id"].clone()).unwrap();
    drain(&app, agent).await;
    drain(&app, bot).await;

    let worktree = std::fs::canonicalize(&data)
        .unwrap()
        .join("worktrees")
        .join(agent.to_string());
    assert_ne!(worktree, project.directory);
    assert!(worktree.is_dir(), "missing worktree {}", worktree.display());
    assert_eq!(app.workspace(agent).await.unwrap().id, project.id);
    assert_eq!(
        git_stdout(&worktree, &["symbolic-ref", "--short", "HEAD"]),
        "feature/agent"
    );
    assert_eq!(git_stdout(&worktree, &["rev-parse", "HEAD"]), original_head);
    assert_eq!(
        std::fs::read_to_string(worktree.join("initial.txt")).unwrap(),
        "initial"
    );
    assert!(!project.directory.join("initial.txt").exists());
    assert!(!worktree.join("uncommitted.txt").exists());
    assert_eq!(
        std::fs::read_to_string(project.directory.join("uncommitted.txt")).unwrap(),
        "local\n"
    );
    assert_eq!(
        git_stdout(&project.directory, &["symbolic-ref", "--short", "HEAD"]),
        original_branch
    );
    assert_eq!(
        git_stdout(&project.directory, &["rev-parse", "HEAD"]),
        original_head
    );

    let followup = script(&[(
        "write",
        json!({"path": "followup.txt", "content": "followup"}),
    )]);
    let assign_input = script(&[(
        "assign_task",
        json!({"agent_id": agent, "message": followup}),
    )]);
    send(&app, bot, &assign_input).await;
    drain(&app, agent).await;
    drain(&app, bot).await;
    assert_eq!(
        std::fs::read_to_string(worktree.join("followup.txt")).unwrap(),
        "followup"
    );
    assert!(!project.directory.join("followup.txt").exists());
    assert_eq!(app.workspace(agent).await.unwrap().id, project.id);

    let conflict = script(&[(
        "create_project_agent",
        json!({
            "project_id": project.id,
            "name": "Conflict",
            "task": "conflict",
            "git_branch": {"kind": "new", "name": "feature/agent"},
        }),
    )]);
    send(&app, bot, &conflict).await;
    assert_eq!(
        model
            .last_call(bot, &conflict, "create_project_agent")
            .result,
        Err("identity or revision conflict".into())
    );
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn unauthorized_project_agent_branch_has_no_git_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let allowed = directory(dir.path(), "allowed");
    let secret_repo = directory(dir.path(), "secret");
    init_git_repo(&secret_repo);
    let model = Arc::new(ScriptedModel::default());
    let data = dir.path().join("data");
    let app = open(
        &data,
        model.clone(),
        Harness::default()
            .plugin(ash_worktree::GitWorktree)
            .plugin(ProjectManagement),
    )
    .await;
    let allowed = app
        .create_project(allowed, Some("Allowed".into()))
        .await
        .unwrap();
    let secret = app
        .create_project(secret_repo.clone(), Some("Secret".into()))
        .await
        .unwrap();
    let bot = create_bot(&app, "Coordinator", vec![allowed.id]).await;

    let input = script(&[(
        "create_project_agent",
        json!({
            "project_id": secret.id,
            "name": "Bad",
            "task": "nope",
            "git_branch": {"kind": "new", "name": "should-not-exist"},
        }),
    )]);
    send(&app, bot, &input).await;
    assert_eq!(
        model.last_call(bot, &input, "create_project_agent").result,
        Err("forbidden".into())
    );
    assert!(!git_output(
        &secret_repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            "refs/heads/should-not-exist"
        ]
    )
    .status
    .success());
    let worktrees = git_stdout(&secret_repo, &["worktree", "list", "--porcelain"]);
    assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
    assert!(
        !data.join("worktrees").exists(),
        "unauthorized creation must not provision worktrees"
    );
    app.shutdown().await.unwrap();
}
