//! Public refresh boundaries for independently bound execution resources.
use ash_agent::{AgentConfig, Profile};
use ash_app::{App, AppConfig, Models, Project};
use ash_core::{
    ContextUpdate, ItemId, ModelClient, ModelEvent, ModelId, ModelItem, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason, ToolCallId, TurnResult,
};
use futures::StreamExt;
use serde_json::json;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Scripted {
    scripts: Mutex<HashMap<SessionId, Vec<Vec<ModelEvent>>>>,
    requests: Mutex<HashMap<SessionId, Vec<ModelRequest>>>,
    gates: Mutex<HashMap<SessionId, Arc<Notify>>>,
    started: Notify,
}
impl ModelClient for Scripted {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let session = request.session_id.unwrap();
        let mut requests = self.requests.lock().unwrap();
        let requests = requests.entry(session).or_default();
        let index = requests.len();
        let events = self.scripts.lock().unwrap()[&session][index].clone();
        requests.push(request);
        let gate = (index == 0).then(|| self.gates.lock().unwrap()[&session].clone());
        self.started.notify_one();
        Ok(Box::pin(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.notified().await;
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
impl Scripted {
    fn install(&self, session: SessionId, responses: Vec<Vec<ModelEvent>>) -> Arc<Notify> {
        self.scripts.lock().unwrap().insert(session, responses);
        let gate = Arc::new(Notify::new());
        self.gates.lock().unwrap().insert(session, gate.clone());
        gate
    }
    async fn first_request(&self, session: SessionId) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if self.requests.lock().unwrap().contains_key(&session) {
                    return;
                }
                self.started.notified().await;
            }
        })
        .await
        .unwrap();
    }
}

fn call(name: &str, input: serde_json::Value) -> ModelEvent {
    ModelEvent::ToolCall {
        id: ToolCallId::new(),
        name: name.into(),
        arguments: input.to_string(),
    }
}
fn done() -> Vec<ModelEvent> {
    vec![ModelEvent::Text("confirmed".into())]
}
fn definition(tools: &str, skills: &str) -> AgentConfig {
    AgentConfig::new(ModelId::new("fixture/model"), Some(Profile::parse("refresh", &format!("---\ndescription: Workspace refresh fixture\ntools: '{tools}'\nskills: [{skills}]\nmcp_servers: []\n---\nUse the selected resources.")).unwrap()), None)
}
async fn open(data: &Path, model: Arc<Scripted>) -> App {
    let models = Models::from_config(serde_json::from_value(json!({"providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("fixture/model", model).unwrap();
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap()
}
async fn resources(app: &App, path: &Path) -> [Project; 3] {
    let mut projects = Vec::new();
    for name in ["owner", "first", "second"] {
        let directory = path.join(name);
        std::fs::create_dir(&directory).unwrap();
        projects.push(app.create_project(directory, None).await.unwrap());
    }
    projects.try_into().unwrap()
}
async fn submit(app: &App, session: SessionId) {
    app.followup(
        app.session(session)
            .await
            .unwrap()
            .session
            .selected_branch_id,
        ItemId::new(),
        "inspect and apply".into(),
        None,
    )
    .await
    .unwrap();
}
async fn drain(app: &App, session: SessionId) {
    tokio::time::timeout(Duration::from_secs(10), app.drain(session))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        app.session(session).await.unwrap().last_result,
        Some(TurnResult::Stopped(StopReason::EndTurn))
    );
}
fn has_rule(request: &ModelRequest, workspace: &Project, body: &str) -> bool {
    request.context.effective_context().iter().any(|record| matches!(&record.update, ContextUpdate::Instructions { files } if files.iter().any(|file| Path::new(&file.path) == workspace.directory.join("AGENTS.md") && file.body == body)))
}
fn assert_environment(request: &ModelRequest, workspace: &Project) {
    assert!(request.context.effective_context().iter().any(|record| matches!(&record.update, ContextUpdate::Environment { environment } if Path::new(&environment.cwd) == workspace.directory)));
}
fn skill(workspace: &Project, body: &str) {
    let directory = workspace.directory.join(".agents/skills/refresh-fixture");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: refresh-fixture\ndescription: {body}\n---\n{body}"),
    )
    .unwrap();
}

#[tokio::test]
async fn changing_one_workspaces_rules_blocks_its_entire_old_batch_without_affecting_the_other() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let [owner, first, second] = resources(&app, directory.path()).await;
    // Neither owner nor ancestor instructions are part of the execution directory scope.
    std::fs::write(directory.path().join("AGENTS.md"), "not inherited ancestor").unwrap();
    std::fs::write(owner.directory.join("AGENTS.md"), "not inherited owner").unwrap();
    let mut sessions = Vec::new();
    for (workspace, name) in [(&first, "first-old"), (&second, "second-stable")] {
        std::fs::write(workspace.directory.join("AGENTS.md"), name).unwrap();
        let session = SessionId::new();
        app.create_session_in_workspace(
            session,
            owner.id,
            definition("write, bash", ""),
            workspace.id,
        )
        .await
        .unwrap();
        let stale = vec![
            call(
                "write",
                json!({"path":"initial-write", "content":"initial"}),
            ),
            call("bash", json!({"command":"printf initial > initial-shell"})),
        ];
        let responses = if workspace.id == first.id {
            vec![
                stale,
                vec![call(
                    "write",
                    json!({"path":"approved", "content":"new decision"}),
                )],
                done(),
            ]
        } else {
            vec![stale, done()]
        };
        let release = model.install(session, responses);
        submit(&app, session).await;
        model.first_request(session).await;
        sessions.push((session, release));
    }
    std::fs::write(first.directory.join("AGENTS.md"), "first-new").unwrap();
    for (_, release) in &sessions {
        release.notify_one();
    }
    for (session, _) in &sessions {
        drain(&app, *session).await;
    }
    assert!(!first.directory.join("initial-write").exists());
    assert!(!first.directory.join("initial-shell").exists());
    assert_eq!(
        std::fs::read_to_string(first.directory.join("approved")).unwrap(),
        "new decision"
    );
    assert_eq!(
        std::fs::read_to_string(second.directory.join("initial-write")).unwrap(),
        "initial"
    );
    assert_eq!(
        std::fs::read_to_string(second.directory.join("initial-shell")).unwrap(),
        "initial"
    );
    assert!(!owner.directory.join("approved").exists());
    {
        let requests = model.requests.lock().unwrap();
        let changed = &requests[&sessions[0].0];
        assert_eq!(changed.len(), 3);
        assert!(has_rule(&changed[0], &first, "first-old"));
        assert!(has_rule(&changed[1], &first, "first-new"));
        let calls = changed[1]
            .context
            .current()
            .unwrap()
            .1
            .iter()
            .filter_map(|item| item.tool_call())
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call
            .result
            .as_ref()
            .is_err_and(|error| error.contains("Not executed: instructions changed"))));
        for (index, workspace) in [(0, &first), (1, &second)] {
            let requests = &requests[&sessions[index].0];
            if index == 1 {
                assert_eq!(requests.len(), 2);
            }
            for request in requests {
                assert_environment(request, workspace);
                assert!(request.context.effective_context().iter().all(|record| {
                    match &record.update {
                        ContextUpdate::Instructions { files } => files.iter().all(|file| {
                            file.body != "not inherited ancestor"
                                && file.body != "not inherited owner"
                        }),
                        _ => true,
                    }
                }));
            }
        }
    }
    app.shutdown().await.unwrap();
}

#[tokio::test]
async fn skill_refresh_observes_each_bound_directory_at_the_next_normal_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Scripted::default());
    let app = open(&directory.path().join("data"), model.clone()).await;
    let [owner, first, second] = resources(&app, directory.path()).await;
    let mut sessions = Vec::new();
    for (workspace, body) in [(&first, "first-old-body"), (&second, "second-stable-body")] {
        skill(workspace, body);
        let session = SessionId::new();
        app.create_session_in_workspace(
            session,
            owner.id,
            definition("skill", "refresh-fixture"),
            workspace.id,
        )
        .await
        .unwrap();
        let load = || vec![call("skill", json!({"name":"refresh-fixture"}))];
        let release = model.install(session, vec![load(), load(), done()]);
        submit(&app, session).await;
        model.first_request(session).await;
        sessions.push((session, release));
    }
    skill(&first, "first-new-body");
    app.reload_skills().await.unwrap();
    for (_, release) in &sessions {
        release.notify_one();
    }
    for (session, _) in &sessions {
        drain(&app, *session).await;
    }
    {
        let requests = model.requests.lock().unwrap();
        for (index, workspace, old, new) in [
            (0, &first, "first-old-body", "first-new-body"),
            (1, &second, "second-stable-body", "second-stable-body"),
        ] {
            let requests = &requests[&sessions[index].0];
            assert_eq!(requests.len(), 3);
            for (round, request) in requests.iter().enumerate() {
                assert_environment(request, workspace);
                let body = if round == 0 { old } else { new };
                assert!(request.context.effective_context().iter().any(|record| matches!(&record.update, ContextUpdate::SkillCatalog { entries } if entries.len()==1 && entries[0].description == body)));
            }
            let outputs = requests[2]
                .context
                .current()
                .unwrap()
                .1
                .iter()
                .filter_map(|item| match item.as_ref() {
                    ModelItem::ToolCall(call) if call.name == "skill" => {
                        Some(&call.result.as_ref().unwrap().text)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(outputs.len(), 2);
            assert!(outputs[0].contains(old));
            assert!(outputs[1].contains(new));
            assert!(outputs
                .iter()
                .all(|text| text.contains(workspace.directory.to_str().unwrap())));
            if index == 1 {
                assert!(outputs.iter().all(|text| !text.contains("first-new-body")));
            }
        }
    }
    app.shutdown().await.unwrap();
}
