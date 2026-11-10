use super::*;
use ash_core::{ContextUpdate, Item};
use std::{path::PathBuf, sync::Mutex};

fn old_continuation() -> ModelEvent {
    ModelEvent::Continuation(ash_core::Continuation {
        tools_hash: None,
        protocol: "openai".into(),
        model: "m".into(),
        data: serde_json::json!({"opaque": "before-reset"}),
    })
}

fn response(events: impl IntoIterator<Item = ModelEvent>) -> ModelStream {
    Box::pin(futures::stream::iter(
        events
            .into_iter()
            .chain([ModelEvent::Stop(StopReason::EndTurn)])
            .map(Ok)
            .collect::<Vec<_>>(),
    ))
}

fn has_old_continuation(request: &ModelRequest) -> bool {
    request
        .context
        .history()
        .iter()
        .flat_map(|(_, items)| items.iter())
        .chain(
            request
                .context
                .current()
                .into_iter()
                .flat_map(|(_, items)| items),
        )
        .any(|item| {
            matches!(item.as_ref(), Item::Continuation(data)
                if data.data["opaque"] == "before-reset")
        })
}

fn fixture_skill(directory: &std::path::Path) {
    let path = directory.join(".agents/skills/prompt-fixture");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("SKILL.md"),
        "---\nname: prompt-fixture\ndescription: Prompt recovery fixture\n---\nFrozen active skill body",
    )
    .unwrap();
}

async fn execute(app: &App, session: SessionId, text: &str) {
    send(app, session, MessageId::new(), text.into(), None)
        .await
        .unwrap();
    app.drain(session).await.unwrap();
    assert_eq!(
        app.session(session).await.unwrap().last_result,
        Some(MessageResult::Stopped(StopReason::EndTurn))
    );
}

#[derive(Default)]
struct ToolRestorationModel(Mutex<Vec<ModelRequest>>);

impl ModelClient for ToolRestorationModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let mut requests = self.0.lock().unwrap();
        let first = requests.is_empty();
        requests.push(request);
        let events = first
            .then(old_continuation)
            .into_iter()
            .chain([ModelEvent::Text("answer without a new continuation".into())]);
        Ok(response(events))
    }
}

#[tokio::test]
async fn restoring_a_tool_set_after_restart_does_not_revive_reset_continuations() {
    let directory = tempfile::tempdir().unwrap();
    fixture_skill(directory.path());
    let model = Arc::new(ToolRestorationModel::default());
    let app = open(directory.path(), model.clone()).await;
    let session = root(&app, directory.path()).await;
    execute(&app, session, "first tool set A").await;
    app.shutdown().await.unwrap();

    let app = open(directory.path(), model.clone()).await;
    execute(&app, session, "stable tool set A after restart").await;
    let disabled_skills = ash_agent::Skill::discover(directory.path())
        .unwrap()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    app.save_extension_configuration(crate::ExtensionConfiguration {
        disabled_skills,
        ..Default::default()
    })
    .await
    .unwrap();
    app.shutdown().await.unwrap();

    let app = open(directory.path(), model.clone()).await;
    execute(&app, session, "tool set B without the skill loader").await;
    let history = app.export_history(session).await.unwrap();
    assert!(history
        .iter()
        .flat_map(|message| &message.parts)
        .any(|part| matches!(part.body, PartBody::ContinuationReset)));
    assert!(history
        .iter()
        .flat_map(|message| &message.parts)
        .any(|part| part
            .provider
            .as_ref()
            .is_some_and(|provider| { provider.data["opaque"] == "before-reset" })));
    app.save_extension_configuration(crate::ExtensionConfiguration::default())
        .await
        .unwrap();
    app.shutdown().await.unwrap();

    let app = open(directory.path(), model.clone()).await;
    execute(&app, session, "restored tool set A after restart").await;
    app.shutdown().await.unwrap();

    let requests = model.0.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].tools, requests[1].tools);
    assert_ne!(requests[0].tools, requests[2].tools);
    assert_eq!(requests[0].tools, requests[3].tools);
    assert!(requests[0].tools.iter().any(|tool| tool.name == "skill"));
    assert!(!requests[2].tools.iter().any(|tool| tool.name == "skill"));
    assert_eq!(
        requests
            .iter()
            .map(has_old_continuation)
            .collect::<Vec<_>>(),
        [false, true, false, false],
        "The positive control reuses A; B must invalidate it durably before A returns"
    );
}

struct ChangedInstructionsModel {
    directory: PathBuf,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ModelClient for ChangedInstructionsModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let mut requests = self.requests.lock().unwrap();
        let first = requests.is_empty();
        requests.push(request);
        if first {
            std::fs::write(self.directory.join("AGENTS.md"), "Changed cwd rule").unwrap();
            Ok(response([
                old_continuation(),
                ModelEvent::ToolCall {
                    id: ash_core::ToolCallId::new(),
                    name: "write".into(),
                    arguments: serde_json::json!({
                        "path": "must-not-exist.txt", "content": "blocked"
                    })
                    .to_string(),
                },
            ]))
        } else {
            Ok(response([ModelEvent::Text(
                "answer without a new continuation".into(),
            )]))
        }
    }
}

async fn open_with_fixture_skill(path: &std::path::Path, model: Arc<dyn ModelClient>) -> App {
    App::open(
        AppConfig {
            data_dir: path.into(),
            skill: Some("prompt-fixture".into()),
            ..Default::default()
        },
        models(model),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn rejected_tool_batches_keep_the_system_fixed_and_reset_continuations_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    fixture_skill(directory.path());
    std::fs::write(directory.path().join("AGENTS.md"), "Original cwd rule").unwrap();
    let model = Arc::new(ChangedInstructionsModel {
        directory: directory.path().into(),
        requests: Mutex::default(),
    });
    let app = open_with_fixture_skill(directory.path(), model.clone()).await;
    let session = root(&app, directory.path()).await;
    execute(
        &app,
        session,
        "propose a write under the original instructions",
    )
    .await;
    assert!(!directory.path().join("must-not-exist.txt").exists());
    let history = app.export_history(session).await.unwrap();
    let parts = history
        .iter()
        .flat_map(|message| &message.parts)
        .collect::<Vec<_>>();
    let private = parts
        .iter()
        .position(|part| {
            part.provider
                .as_ref()
                .is_some_and(|provider| provider.data["opaque"] == "before-reset")
        })
        .unwrap();
    let reset = parts
        .iter()
        .position(|part| matches!(part.body, PartBody::ContinuationReset))
        .unwrap();
    assert!(
        private < reset,
        "Reset follows the response's opaque provider Part"
    );
    assert!(parts
        .iter()
        .any(|part| part.tool_call().is_some_and(|call| {
            call.result
                .as_ref()
                .is_err_and(|error| error.contains("Not executed"))
        })));
    execute(&app, session, "next execution after the rejected batch").await;
    app.shutdown().await.unwrap();

    let app = open_with_fixture_skill(directory.path(), model.clone()).await;
    execute(&app, session, "next execution after restoring the App").await;
    app.shutdown().await.unwrap();

    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests
        .iter()
        .all(|request| !has_old_continuation(request)));
    assert!(requests[1]
        .context
        .current()
        .unwrap()
        .1
        .iter()
        .filter_map(|item| item.tool_call())
        .any(|call| call
            .result
            .as_ref()
            .is_err_and(|error| error.contains("Not executed"))));
    let system = requests[0].system.as_deref().unwrap();
    let baseline = requests[0].context.baseline().unwrap();
    assert!(baseline
        .iter()
        .any(|record| matches!(record.update, ContextUpdate::ActiveSkill { skill: Some(_) })));
    for record in baseline.iter().filter(|record| !record.is_empty()) {
        assert!(
            system.contains(&record.text),
            "Missing initial module: {:?}",
            record.kind()
        );
    }
    assert!(system.contains("Original cwd rule"));
    assert!(system.contains("Frozen active skill body"));
    assert!(!system.contains("Changed cwd rule"));
    for request in &requests[1..] {
        assert_eq!(request.system.as_deref(), Some(system));
        assert!(request.context.context_updates().iter().any(|record| {
            matches!(&record.update, ContextUpdate::Instructions { files }
                if files.iter().any(|file| file.body == "Changed cwd rule"))
        }));
    }
}
