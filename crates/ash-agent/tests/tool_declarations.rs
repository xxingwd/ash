//! Extension vocabularies validate strict profiles without supplying executors.
use ash_agent::{
    engine::Limits,
    memory::{self, RunRequest, RunResult},
    Agent, AgentConfig, Profile,
};
use ash_core::{
    define_tool, AshError, CancellationToken, ContextUpdate, Extension, Input, ModelClient,
    ModelContext, ModelEvent, ModelId, ModelRequest, ModelStream, PartBody, PrepareContext,
    PrepareOutput, ProtocolError, SkillEntry, StopReason, Tool, ToolCallId, ToolContribution,
    ToolEffect, ToolOutput, ToolPolicy, ToolProgress, TurnResult,
};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Semaphore;

struct Source {
    id: &'static str,
    names: &'static [&'static str],
    tools: Option<Vec<Arc<dyn Tool>>>,
    withdraw_after: Option<Arc<AtomicUsize>>,
}

#[async_trait::async_trait]
impl Extension for Source {
    fn id(&self) -> &str {
        self.id
    }

    fn tool_names(&self) -> &[&str] {
        self.names
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        let tools = self.tools.as_ref().map(|tools| ToolContribution {
            tools: if self
                .withdraw_after
                .as_ref()
                .is_some_and(|calls| calls.load(Ordering::SeqCst) > 0)
            {
                vec![]
            } else {
                tools.clone()
            },
            policy: ToolPolicy::Selected,
        });
        Ok(PrepareOutput {
            tools,
            sections: if self.withdraw_after.is_some() {
                vec![ContextUpdate::SkillCatalog {
                    entries: vec![SkillEntry {
                        name: "fixture".into(),
                        description: "A previously loaded tool must not survive withdrawal".into(),
                        tools: vec!["read".into()],
                    }],
                }]
            } else {
                vec![]
            },
        })
    }
}

// Omitting tool_names remains source-compatible and grants no product-specific vocabulary.
struct UndeclaredCollaboration;
#[async_trait::async_trait]
impl Extension for UndeclaredCollaboration {
    fn id(&self) -> &str {
        "collaboration"
    }

    async fn prepare(&self, _: &PrepareContext<'_>) -> Result<PrepareOutput, AshError> {
        Ok(PrepareOutput {
            sections: vec![],
            tools: Some(ToolContribution {
                tools: vec![],
                policy: ToolPolicy::Selected,
            }),
        })
    }
}

#[derive(Default)]
struct ScriptedModel {
    calls: &'static [&'static str],
    requests: Mutex<Vec<ModelRequest>>,
}
impl ModelClient for ScriptedModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let mut requests = self.requests.lock().unwrap();
        let event = match self.calls.get(requests.len()) {
            Some(name) => ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: (*name).into(),
                arguments: "{}".into(),
            },
            None => ModelEvent::Text("finished".into()),
        };
        requests.push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

fn read_tool(executions: Arc<AtomicUsize>, effect: bool) -> Arc<dyn Tool> {
    define_tool(
        "read",
        "Return deterministic evidence",
        move |_, _: serde_json::Value| {
            let executions = executions.clone();
            async move {
                executions.fetch_add(1, Ordering::SeqCst);
                Ok(ToolOutput {
                    text: "read executed".into(),
                    effects: if effect {
                        vec![ToolEffect::SkillLoaded {
                            name: "fixture".into(),
                            tools: vec!["read".into()],
                        }]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                })
            }
        },
    )
    .unwrap()
}

fn profile(tools: &str) -> Profile {
    Profile::parse("fixture", &format!(
        "---\ndescription: Explicit tool declaration fixture\ntools: '{tools}'\nskills: []\nmcp_servers: []\n---\nUse only the supplied task."
    )).unwrap()
}

async fn run(profile: Profile, source: Arc<dyn Extension>, model: Arc<ScriptedModel>) -> RunResult {
    let agent = Agent::new(ModelId::new("fixture"), vec![])
        .configure(&AgentConfig::new(
            ModelId::new("fixture"),
            Some(profile),
            None,
        ))
        .unwrap()
        .with_extensions(vec![source]);
    let request = RunRequest::new(
        ModelContext::default().with_current(Input::from("fixture input"), vec![]),
        CancellationToken::new(),
        Limits {
            models: Arc::new(Semaphore::new(1)),
            tools: Arc::new(Semaphore::new(1)),
        },
    );
    let (mut handle, observer) = memory::run(model, agent, request).unwrap();
    drop(observer);
    // Each scripted model emits a bounded list of calls followed by a final answer.
    let result = tokio::time::timeout(Duration::from_secs(5), handle.wait()).await;
    if result.is_err() {
        handle.cancel();
    }
    result.unwrap().unwrap()
}

fn assert_missing(result: &RunResult, name: &str, model: &ScriptedModel) {
    assert!(matches!(&result.outcome.result, TurnResult::Failed(error) if error.contains(name)));
    assert!(matches!(&result.error, Some(AshError::Config(_))));
    assert!(model.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn arbitrary_source_vocabulary_accepts_optional_names_without_creating_executors() {
    let executions = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(Source {
        id: "consumer-owned-capabilities",
        names: &["read", "optional"],
        tools: Some(vec![read_tool(executions.clone(), false)]),
        withdraw_after: None,
    });
    let model = Arc::new(ScriptedModel {
        calls: &["read", "optional"],
        ..Default::default()
    });
    let result = run(profile("read, optional"), source, model.clone()).await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.outcome.result,
        TurnResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    assert!(result.parts.iter().any(|part| matches!(&part.body,
        PartBody::Output(ash_core::ItemBody::Tool { name, progress: ToolProgress::Finished { result: Ok(output), .. }, .. })
            if name == "read" && output.text == "read executed")));
    assert!(result.parts.iter().any(|part| matches!(&part.body,
        PartBody::Output(ash_core::ItemBody::Tool { name, progress: ToolProgress::Finished { result: Err(error), .. }, .. })
            if name == "optional" && error.contains("unknown tool: optional"))));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in requests.iter() {
        assert_eq!(
            request
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            ["read"]
        );
    }
}

#[tokio::test]
async fn collaboration_source_id_without_a_declaration_has_no_special_profile_privileges() {
    let model = Arc::new(ScriptedModel::default());
    let result = run(
        profile("spawn_agent"),
        Arc::new(UndeclaredCollaboration),
        model.clone(),
    )
    .await;
    assert_missing(&result, "spawn_agent", &model);
}

#[tokio::test]
async fn vocabulary_is_inactive_until_the_source_contributes_tools() {
    let model = Arc::new(ScriptedModel::default());
    let result = run(
        profile("optional"),
        Arc::new(Source {
            id: "notes-only-source",
            names: &["optional"],
            tools: None,
            withdraw_after: None,
        }),
        model.clone(),
    )
    .await;
    assert_missing(&result, "optional", &model);
}

#[tokio::test]
async fn strict_profiles_still_reject_names_outside_the_declared_vocabulary() {
    let executions = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(ScriptedModel::default());
    let result = run(
        profile("read, optional_typo"),
        Arc::new(Source {
            id: "explicit-source",
            names: &["read", "optional"],
            tools: Some(vec![read_tool(executions.clone(), false)]),
            withdraw_after: None,
        }),
        model.clone(),
    )
    .await;
    assert_missing(&result, "optional_typo", &model);
    assert_eq!(executions.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn empty_contributions_withdraw_executors_without_reviving_them_from_loaded_skill_effects() {
    let executions = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(ScriptedModel {
        calls: &["read", "read"],
        ..Default::default()
    });
    let result = run(
        profile("read, optional"),
        Arc::new(Source {
            id: "skills",
            names: &["read", "optional"],
            tools: Some(vec![read_tool(executions.clone(), true)]),
            withdraw_after: Some(executions.clone()),
        }),
        model.clone(),
    )
    .await;
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(
        result.outcome.result,
        TurnResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(executions.load(Ordering::SeqCst), 1);
    let calls = result
        .parts
        .iter()
        .filter_map(|part| match &part.body {
            PartBody::Output(ash_core::ItemBody::Tool {
                name,
                progress: ToolProgress::Finished { result, .. },
                ..
            }) if name == "read" => Some(result),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert!(
        matches!(&calls[0], Ok(output) if output.effects == vec![ToolEffect::SkillLoaded { name: "fixture".into(), tools: vec!["read".into()] }])
    );
    assert!(matches!(&calls[1], Err(error) if error.contains("unknown tool: read")));
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["read"]
    );
    assert!(requests[1..].iter().all(|request| request.tools.is_empty()));
}
