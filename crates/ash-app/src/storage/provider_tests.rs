use super::*;
use crate::execution::{self, ExecutionRequest};
use crate::storage::Store;
use ash_agent::{engine::Limits, AgentConfig};
use ash_core::{
    Continuation, Input, ModelClient, ModelEvent, ModelId, ModelItem, ModelRequest, ModelStream,
    ProtocolError, SessionId, StopReason,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Semaphore;

const ROUTE: &str = "fixture/provider";
const PRIVATE: &str = "synthetic-provider-state";

struct FakeProvider(AtomicUsize);
impl ModelClient for FakeProvider {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let count = self.0.fetch_add(1, Ordering::Relaxed);
        let output = if count == 0 {
            assert!(request.context.history().is_empty());
            vec![
                ModelEvent::Continuation(Continuation {
                    tools_hash: None,
                    protocol: "fixture".into(),
                    model: "wire-fixture".into(),
                    data: serde_json::json!({"marker": PRIVATE}),
                }),
                ModelEvent::Text("answer one".into()),
            ]
        } else {
            let [(_, items)] = request.context.history() else {
                panic!("expected one replayed exchange")
            };
            assert!(matches!(&items[..], [continuation, text, end]
                if matches!(continuation.as_ref(), ModelItem::Continuation(value)
                    if value.protocol == "fixture" && value.model == "wire-fixture" && value.data["marker"] == PRIVATE)
                    && matches!(text.as_ref(), ModelItem::Text(text) if text == "answer one")
                    && matches!(end.as_ref(), ModelItem::ResponseEnd)));
            vec![ModelEvent::Text("answer two".into())]
        };
        Ok(Box::pin(futures::stream::iter(
            output
                .into_iter()
                .chain([ModelEvent::Stop(StopReason::EndTurn)])
                .map(Ok),
        )))
    }
}

fn fixture() -> (Connection, BranchScope) {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    crate::storage::database::initialize(&c).unwrap();
    let scope = BranchScope {
        session_id: SessionId::from(Uuid::from_u128(1)),
        branch_id: BranchId::from(Uuid::from_u128(2)),
    };
    let project = Uuid::from_u128(3).to_string();
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
        [&project],
    )
    .unwrap();
    tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
        VALUES (?1,?2,?1,?3,'fixture',?4,?5,?5,?6)", params![scope.session_id.to_string(), project, scope.branch_id.to_string(), crate::storage::encode(&AgentConfig::new(ModelId::new(ROUTE), None, None)).unwrap(), "2026-01-01T00:00:00Z", crate::storage::encode(&Usage::default()).unwrap()]).unwrap();
    tx.execute(
        "INSERT INTO branches(id,session_id) VALUES (?1,?2)",
        params![scope.branch_id.to_string(), scope.session_id.to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO session_workspaces VALUES (?1,?2)",
        params![scope.session_id.to_string(), project],
    )
    .unwrap();
    tx.commit().unwrap();
    (c, scope)
}

#[test]
fn provider_floor_preserves_public_history_and_drops_old_continuations() {
    let (mut c, scope) = fixture();
    let mut owner = SessionOwner::load(&mut c, scope).unwrap();
    let input = ItemId::from(Uuid::from_u128(10));
    owner
        .send_text(
            &mut c,
            scope,
            input,
            ash_core::InputMode::Followup,
            "provider floor input",
        )
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, scope, input).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let answer = ItemId::from(Uuid::from_u128(11));
    owner
        .start_assistant_text(&mut c, execution, answer, "public answer")
        .unwrap();
    owner
        .confirm_response(
            &mut c,
            execution,
            &[],
            ProviderResponse {
                usage_delta: Default::default(),
                id: ItemId::from(Uuid::from_u128(12)),
                atoms: vec![ProviderAtom {
                    after: 1,
                    data: ash_core::ProviderData {
                        tools_hash: None,
                        route: ROUTE.into(),
                        protocol: "fixture".into(),
                        model: "model".into(),
                        data: serde_json::json!({"private": PRIVATE}),
                    },
                }],
                reset: false,
                ends_response: true,
                budget: None,
            },
        )
        .unwrap();
    owner
        .finish(
            &mut c,
            execution,
            crate::storage::session::ExecutionOutcome::Done,
        )
        .unwrap();
    let second_input = ItemId::from(Uuid::from_u128(20));
    owner
        .send_text(
            &mut c,
            scope,
            second_input,
            ash_core::InputMode::Followup,
            "second input",
        )
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, scope, second_input).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    let second_answer = ItemId::from(Uuid::from_u128(21));
    owner
        .start_assistant_text(&mut c, execution, second_answer, "second answer")
        .unwrap();
    owner
        .settle_assistant_text(&mut c, execution, second_answer, "second answer".len())
        .unwrap();
    owner
        .finish(
            &mut c,
            execution,
            crate::storage::session::ExecutionOutcome::Done,
        )
        .unwrap();
    let (provider_position, head) = c.query_row(
        "SELECT i.position,b.head_position FROM items i JOIN branches b ON b.id=i.branch_id WHERE i.kind='provider_response'",
        [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    ).unwrap();
    c.execute(
        "UPDATE branches SET provider_floor=?2 WHERE id=?1",
        params![scope.branch_id.to_string(), provider_position],
    )
    .unwrap();
    let cut = super::super::branch(&c, scope).unwrap().head.unwrap();
    let replayed =
        super::super::model_history::project(&c, scope, Some(cut), &Input { content: vec![] })
            .unwrap();
    let [(_, first), (_, second)] = replayed.history() else {
        panic!("expected two complete exchanges")
    };
    assert!(matches!(&first[..], [text, end]
        if matches!(text.as_ref(), ModelItem::Text(text) if text == "public answer")
            && matches!(end.as_ref(), ModelItem::ResponseEnd)));
    assert!(matches!(&second[..], [text, end]
        if matches!(text.as_ref(), ModelItem::Text(text) if text == "second answer")
            && matches!(end.as_ref(), ModelItem::ResponseEnd)));
    assert!(head > provider_position);
}

#[test]
fn response_calibration_replays_at_end_and_clears_at_explicit_reset() {
    let (mut c, scope) = fixture();
    let mut owner = SessionOwner::load(&mut c, scope).unwrap();
    let input = ItemId::new();
    owner
        .send_text(
            &mut c,
            scope,
            input,
            ash_core::InputMode::Followup,
            "question",
        )
        .unwrap();
    let (execution, claim, _, _) = owner.start_execution(&mut c, scope, input).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claim.position)
        .unwrap();
    owner
        .start_assistant_text(&mut c, execution, ItemId::new(), "answer")
        .unwrap();
    let budget = BudgetCheckpoint {
        version: 1,
        scope: ash_core::RequestScope {
            identity: "fixture".into(),
            prefix_len: 1,
            prefix_hash: "fixture".into(),
        },
        estimated_input: 11,
        observed_input: 17,
    };
    let (end, _) = owner
        .confirm_response(
            &mut c,
            execution,
            &[],
            ProviderResponse {
                usage_delta: Default::default(),
                id: ItemId::new(),
                atoms: vec![],
                reset: false,
                ends_response: true,
                budget: Some(budget.clone()),
            },
        )
        .unwrap();
    let (reset, _) = owner
        .confirm_response(
            &mut c,
            execution,
            &[],
            ProviderResponse {
                usage_delta: Default::default(),
                id: ItemId::new(),
                atoms: vec![],
                reset: true,
                ends_response: false,
                budget: None,
            },
        )
        .unwrap();
    let project = |cut| {
        super::super::model_history::project(&c, scope, Some(cut), &Input::user("next")).unwrap()
    };
    assert_eq!(project(end).budget_checkpoint(), Some(&budget));
    let after_reset = project(reset);
    assert!(after_reset.budget_checkpoint().is_none());
    assert!(matches!(
        after_reset.history()[0].1.last().map(Arc::as_ref),
        Some(ModelItem::ContinuationReset)
    ));
}

#[tokio::test]
async fn provider_replays_exact_private_atom_to_fake_provider_but_not_the_copy() {
    let (c, scope) = fixture();
    let (store, worker) = Store::in_memory_fixture(c);
    store.initialize_sessions().await.unwrap();
    let model = Arc::new(FakeProvider(AtomicUsize::new(0)));
    for (id, prompt) in [(10, "input one"), (20, "input two")] {
        let item = ItemId::from(Uuid::from_u128(id));
        store
            .with_session(scope, move |c, owner| {
                owner.send_text(c, scope, item, ash_core::InputMode::Followup, prompt)
            })
            .await
            .unwrap();
        let admitted = execution::admit(&store, scope, move |c, owner| {
            owner.start_execution(c, scope, item)
        })
        .await
        .unwrap();
        let (_, finish) = execution::run(
            store.clone(),
            model.clone(),
            ExecutionRequest {
                root_id: scope.session_id,
                route: ROUTE.into(),
                config: ash_agent::AgentConfig::new(ModelId::new(ROUTE), None, None),
                tool: None,
                host_tools: None,
                child_models: None,
                configured_sources: None,
                context_window: ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                },
            },
            admitted,
        )
        .await
        .unwrap();
        assert_eq!(finish, ExecutionOutcome::Done);
        if id == 10 {
            store
                .with_session(scope, move |c, owner| {
                    let page = owner.history(
                        c,
                        scope,
                        HistoryRead {
                            cut: HistoryCut::Head,
                            direction: HistoryDirection::Recent,
                            limit: 10,
                        },
                    )?;
                    assert_eq!(page.items.len(), 2);
                    assert!(!format!("{page:?}").contains(PRIVATE));
                    let tx = c.transaction().map_err(db)?;
                    let original = crate::storage::get_session(&tx, scope.session_id)?;
                    let destination = SessionId::from(Uuid::from_u128(30));
                    let copied =
                        session_copy::copy_in(&tx, &original, destination, None, || Ok(()))?
                            .unwrap();
                    let cut = branch(&tx, copied)?.head;
                    let rebuilt =
                        model_history::project(&tx, copied, cut, &Input::user("copied input"))?;
                    assert!(rebuilt
                        .history()
                        .iter()
                        .flat_map(|(_, items)| items)
                        .all(|item| !matches!(item.as_ref(), ModelItem::Continuation(_))));
                    assert!(!tx
                        .prepare("PRAGMA foreign_key_check")
                        .map_err(db)?
                        .exists([])
                        .map_err(db)?);
                    // The copy test needs the durable transaction projection, not
                    // a second runtime owner in this fixture.
                    tx.rollback().map_err(db)?;
                    Ok(())
                })
                .await
                .unwrap();
        }
    }
    assert_eq!(model.0.load(Ordering::Relaxed), 2);
    store.close().await.unwrap();
    worker.join().unwrap();
}

const LEADING_ATOMS: usize = 9;

struct MixedProvider {
    reasoning: Option<&'static str>,
}

impl ModelClient for MixedProvider {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let current = &request.context.current().unwrap().1;
        let mut events = if let [(_, items)] = request.context.history() {
            let [batch @ .., answer, end] = items.as_slice() else {
                panic!("missing completed answer")
            };
            assert_mixed_batch(batch, self.reasoning);
            assert_eq!(answer.as_ref(), &ModelItem::Text("batch finished".into()));
            assert_eq!(end.as_ref(), &ModelItem::ResponseEnd);
            vec![ModelEvent::Text("replayed history".into())]
        } else if current.is_empty() {
            let opaque = |order| {
                ModelEvent::Continuation(Continuation {
                    tools_hash: None,
                    protocol: "fixture".into(),
                    model: "wire-fixture".into(),
                    data: serde_json::json!({"marker": PRIVATE, "order": order, "value": "p".repeat(4096)}),
                })
            };
            let tool = |id| ModelEvent::ToolCall {
                id: ash_core::ToolCallId::from_provider(id),
                name: "count_effect".into(),
                arguments: "{}".into(),
            };
            let mut events = (0..LEADING_ATOMS).map(opaque).collect::<Vec<_>>();
            if let Some(reasoning) = self.reasoning {
                events.extend([
                    ModelEvent::Reasoning(reasoning.into()),
                    opaque(LEADING_ATOMS),
                ]);
            }
            let offset = LEADING_ATOMS + usize::from(self.reasoning.is_some());
            events.extend([
                tool("call-1"),
                opaque(offset),
                tool("call-2"),
                opaque(1 + offset),
            ]);
            events
        } else {
            assert_mixed_batch(current, self.reasoning);
            vec![ModelEvent::Text("batch finished".into())]
        };
        events.push(ModelEvent::Stop(StopReason::EndTurn));
        Ok(Box::pin(futures::stream::iter(events.into_iter().map(Ok))))
    }
}

fn assert_mixed_batch(items: &[Arc<ModelItem>], reasoning: Option<&str>) {
    let (leading, rest) = items.split_at(LEADING_ATOMS);
    for (order, atom) in leading.iter().enumerate() {
        assert_private_atom(atom, order);
    }
    let tools = if let Some(reasoning) = reasoning {
        let [thought, after_reasoning, tools @ ..] = rest else {
            panic!("missing reasoning and its private trailer")
        };
        assert!(matches!(thought.as_ref(), ModelItem::Thought { text, .. } if text == reasoning));
        assert_private_atom(after_reasoning, LEADING_ATOMS);
        tools
    } else {
        rest
    };
    let [one, middle, two, last, end] = tools else {
        panic!("wrong mixed tool shape")
    };
    let offset = LEADING_ATOMS + usize::from(reasoning.is_some());
    assert_private_atom(middle, offset);
    assert_private_atom(last, 1 + offset);
    for (id, item) in [("call-1", one), ("call-2", two)] {
        let call = item.tool_call().unwrap();
        assert_eq!(call.id.as_str(), id);
        let result = call.result.as_ref().unwrap();
        assert_eq!(result.text, "counted once");
        assert_eq!(
            result.attachments,
            [ash_core::Content::Text("attachment".into())]
        );
    }
    assert_eq!(end.as_ref(), &ModelItem::ResponseEnd);
}

fn assert_private_atom(item: &ModelItem, order: usize) {
    assert!(matches!(item, ModelItem::Continuation(value)
        if value.data["marker"] == PRIVATE && value.data["order"] == order));
}

#[derive(Deserialize, schemars::JsonSchema)]
struct CounterArgs {}

#[tokio::test]
async fn provider_mixed_batch_replays_exact_order_without_rerunning_tools() {
    mixed_batch_journey(None).await;
}

#[tokio::test]
async fn provider_reasoning_before_tools_replays_exact_private_order_without_rerunning_tools() {
    mixed_batch_journey(Some("public reasoning before the tool batch")).await;
}

async fn mixed_batch_journey(reasoning: Option<&'static str>) {
    let (c, scope) = fixture();
    let (store, worker) = Store::in_memory_fixture(c);
    store.initialize_sessions().await.unwrap();
    let effects = Arc::new(AtomicUsize::new(0));
    let tool = ash_core::define_tool("count_effect", "Count a fixture effect", {
        let effects = effects.clone();
        move |_, _: CounterArgs| {
            let effects = effects.clone();
            async move {
                effects.fetch_add(1, Ordering::Relaxed);
                Ok(ash_core::ToolOutput {
                    text: "counted once".into(),
                    attachments: vec![ash_core::Content::Text("attachment".into())],
                    ..Default::default()
                })
            }
        }
    })
    .unwrap();
    for id in [10, 20] {
        let item = ItemId::from(Uuid::from_u128(id));
        store
            .with_session(scope, move |c, owner| {
                owner.send_text(
                    c,
                    scope,
                    item,
                    ash_core::InputMode::Followup,
                    "fixture input",
                )
            })
            .await
            .unwrap();
        let admitted = execution::admit(&store, scope, move |c, owner| {
            owner.start_execution(c, scope, item)
        })
        .await
        .unwrap();
        let (_, finish) = execution::run(
            store.clone(),
            Arc::new(MixedProvider { reasoning }),
            ExecutionRequest {
                root_id: scope.session_id,
                route: ROUTE.into(),
                config: ash_agent::AgentConfig::new(ModelId::new(ROUTE), None, None),
                tool: Some(tool.clone()),
                host_tools: None,
                child_models: None,
                configured_sources: None,
                context_window: ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                },
            },
            admitted,
        )
        .await
        .unwrap();
        assert_eq!(finish, ExecutionOutcome::Done);
        assert_eq!(effects.load(Ordering::Relaxed), 2);
    }
    store.with_session(scope, move |c, owner| {
        let page = owner.history(c, scope, HistoryRead { cut: HistoryCut::Head, direction: HistoryDirection::Recent, limit: 10 })?;
        assert!(!format!("{page:?}").contains(PRIVATE));
        let process: Vec<_> = page.items.iter().filter(|item| matches!(item, HistoryItem::Reasoning(_) | HistoryItem::Tool(_))).collect();
        let tools = if let Some(reasoning) = reasoning {
            let [HistoryItem::Reasoning(thought), tools @ ..] = process.as_slice() else {
                panic!("public history must start its process items with the reasoning prefix")
            };
            assert_eq!(thought.item.preview.as_ref(), reasoning);
            assert!(!thought.incomplete);
            tools
        } else {
            process.as_slice()
        };
        let [HistoryItem::Tool(one), HistoryItem::Tool(two)] = tools else {
            panic!("public history must show just the two tools after any reasoning")
        };
        assert_eq!(one.item.call_id.as_str(), "call-1");
        assert_eq!(two.item.call_id.as_str(), "call-2");
        assert_eq!(c.query_row("SELECT count(*) FROM items WHERE kind='provider_response' AND visibility='private' AND json_array_length(provider)>0", [], |row| row.get::<_, i64>(0)).map_err(db)?, 1);
        assert!(!c.prepare("PRAGMA foreign_key_check").map_err(db)?.exists([]).map_err(db)?);
        Ok(())
    }).await.unwrap();
    store.close().await.unwrap();
    worker.join().unwrap();
}

struct InterleavedProvider {
    calls: AtomicUsize,
    between_responses: Arc<Semaphore>,
    continue_response: Arc<Semaphore>,
}

impl ModelClient for InterleavedProvider {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let (_, current) = request.context.current().unwrap();
        let history = request.context.history();
        let text = |s: &str| ModelEvent::Text(s.into());
        let thought = |s: &str| ModelEvent::Reasoning(s.into());
        let tool = |id| ModelEvent::ToolCall {
            id: ash_core::ToolCallId::from_provider(id),
            name: "count_effect".into(),
            arguments: "{}".into(),
        };
        let opaque = |order| {
            ModelEvent::Continuation(Continuation {
                tools_hash: None,
                protocol: "fixture".into(),
                model: "wire-fixture".into(),
                data: serde_json::json!({"marker": PRIVATE, "order": order}),
            })
        };
        let mut gate = None;
        let events = match self.calls.fetch_add(1, Ordering::Relaxed) {
            0 => {
                assert!(current.is_empty() && history.is_empty());
                vec![
                    opaque(0),
                    text("pre"),
                    text("face"),
                    thought("plan"),
                    tool("call-1"),
                    opaque(1),
                    text("between"),
                    thought("recheck"),
                    tool("call-2"),
                    thought("review"),
                    text("provisional"),
                    opaque(2),
                ]
            }
            1 => {
                assert!(history.is_empty());
                assert_interleaved_response(current);
                gate = Some(self.continue_response.clone());
                self.between_responses.add_permits(1);
                vec![
                    thought("synthesize"),
                    text("draft answer"),
                    thought("verify"),
                    opaque(3),
                    text("final answer"),
                    thought("trailing reasoning"),
                ]
            }
            2 => {
                assert!(current.is_empty());
                let [(_, previous)] = history else {
                    panic!("expected one completed exchange")
                };
                let (first_response, final_response) = previous.split_at(12);
                assert_interleaved_response(first_response);
                let [synthesize, draft, verify, continuation, answer, trailing, end] =
                    final_response
                else {
                    panic!("expected an independent final response: {final_response:?}")
                };
                assert_thought(synthesize, "synthesize");
                assert_eq!(draft.as_ref(), &ModelItem::Text("draft answer".into()));
                assert_thought(verify, "verify");
                assert_private_atom(continuation, 3);
                assert_eq!(answer.as_ref(), &ModelItem::Text("final answer".into()));
                assert_thought(trailing, "trailing reasoning");
                assert_eq!(end.as_ref(), &ModelItem::ResponseEnd);
                vec![text("next execution")]
            }
            call => panic!("unexpected provider call {call}"),
        };
        let events = events
            .into_iter()
            .chain([ModelEvent::Stop(StopReason::EndTurn)])
            .map(Ok);
        Ok(Box::pin(futures::StreamExt::flatten(
            futures::stream::once(async move {
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                futures::stream::iter(events)
            }),
        )))
    }
}

fn assert_thought(item: &ModelItem, expected: &str) {
    assert!(
        matches!(item, ModelItem::Thought { text, .. } if text == expected),
        "expected thought {expected:?}, got {item:?}"
    );
}

fn assert_interleaved_response(items: &[Arc<ModelItem>]) {
    let [first, preface, plan, one, middle, between, recheck, two, review, provisional, last, end] =
        items
    else {
        panic!("unexpected response order: {items:?}")
    };
    assert_private_atom(first, 0);
    assert_eq!(preface.as_ref(), &ModelItem::Text("preface".into()));
    assert_thought(plan, "plan");
    assert_private_atom(middle, 1);
    assert_eq!(between.as_ref(), &ModelItem::Text("between".into()));
    assert_thought(recheck, "recheck");
    assert_thought(review, "review");
    assert_eq!(provisional.as_ref(), &ModelItem::Text("provisional".into()));
    assert_private_atom(last, 2);
    for (id, item) in [("call-1", one), ("call-2", two)] {
        let call = item.tool_call().unwrap();
        assert_eq!(call.id.as_str(), id);
        assert_eq!(call.result.as_ref().unwrap().text, "counted once");
    }
    assert_eq!(end.as_ref(), &ModelItem::ResponseEnd);
}

fn assert_public_response(page: &HistoryPage, expected: &[&str]) {
    assert!(!page.more);
    assert_eq!(page.through, page.items.last().map(HistoryItem::position));
    assert!(page
        .items
        .windows(2)
        .all(|pair| pair[0].position() < pair[1].position()));
    assert!(!format!("{page:?}").contains(PRIVATE));
    let public: Vec<_> = page
        .items
        .iter()
        .map(|item| match item {
            HistoryItem::Message(message) => {
                let [MessageContentView::Text {
                    text,
                    truncated: false,
                }] = message.item.content.as_slice()
                else {
                    panic!("expected one complete text slot: {message:?}")
                };
                text.as_str()
            }
            HistoryItem::Reasoning(reasoning) => {
                assert!(!reasoning.incomplete);
                reasoning.item.preview.as_ref()
            }
            HistoryItem::Tool(tool) => tool.item.call_id.as_str(),
            other => panic!("unexpected public item {other:?}"),
        })
        .collect();
    assert_eq!(public, expected);
}

#[tokio::test]
async fn provider_interleaves_text_thoughts_and_tools_in_live_history_then_replays_without_rerunning(
) {
    let (c, scope) = fixture();
    let (store, worker) = Store::in_memory_fixture(c);
    store.initialize_sessions().await.unwrap();
    let model = Arc::new(InterleavedProvider {
        calls: AtomicUsize::new(0),
        between_responses: Arc::new(Semaphore::new(0)),
        continue_response: Arc::new(Semaphore::new(0)),
    });
    let effects = Arc::new(AtomicUsize::new(0));
    let tool = ash_core::define_tool("count_effect", "Count a fixture effect", {
        let effects = effects.clone();
        move |_, _: CounterArgs| {
            let effects = effects.clone();
            async move {
                effects.fetch_add(1, Ordering::Relaxed);
                Ok("counted once".to_owned())
            }
        }
    })
    .unwrap();
    const FIRST: &[&str] = &[
        "fixture input",
        "preface",
        "plan",
        "call-1",
        "between",
        "recheck",
        "call-2",
        "review",
        "provisional",
    ];
    const FINAL: &[&str] = &[
        "synthesize",
        "draft answer",
        "verify",
        "final answer",
        "trailing reasoning",
    ];
    for id in [10, 20] {
        let input = ItemId::from(Uuid::from_u128(id));
        store
            .with_session(scope, move |c, owner| {
                owner.send_text(
                    c,
                    scope,
                    input,
                    ash_core::InputMode::Followup,
                    "fixture input",
                )
            })
            .await
            .unwrap();
        let admitted = execution::admit(&store, scope, move |c, owner| {
            owner.start_execution(c, scope, input)
        })
        .await
        .unwrap();
        let run = execution::run(
            store.clone(),
            model.clone(),
            ExecutionRequest {
                root_id: scope.session_id,
                route: ROUTE.into(),
                config: ash_agent::AgentConfig::new(ModelId::new(ROUTE), None, None),
                tool: Some(tool.clone()),
                host_tools: None,
                child_models: None,
                configured_sources: None,
                context_window: ash_agent::DEFAULT_MAX_CONTEXT_TOKENS,
                limits: Limits {
                    models: Arc::new(Semaphore::new(1)),
                },
            },
            admitted,
        );
        let result = if id == 10 {
            let observe = async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    model.between_responses.acquire(),
                )
                .await
                .expect("provider did not reach the next response")
                .unwrap()
                .forget();
                let first = store
                    .with_session(scope, move |c, owner| {
                        let watch = owner.open(c, scope)?;
                        let baseline = &watch.snapshot().baseline;
                        assert!(baseline.execution_id.is_some() && !baseline.tail_closed);
                        let page = owner.history(
                            c,
                            scope,
                            HistoryRead {
                                cut: HistoryCut::Fixed(baseline.history_head),
                                direction: HistoryDirection::Recent,
                                limit: 30,
                            },
                        )?;
                        assert_public_response(&page, FIRST);
                        Ok(page.items)
                    })
                    .await
                    .unwrap();
                model.continue_response.add_permits(1);
                first
            };
            let (result, first) = tokio::join!(run, observe);
            assert_eq!(result.as_ref().unwrap().1, ExecutionOutcome::Done);
            store
                .with_session(scope, move |c, owner| {
                    let watch = owner.open(c, scope)?;
                    let baseline = &watch.snapshot().baseline;
                    assert!(baseline.execution_id.is_none() && baseline.tail_closed);
                    let page = owner.history(
                        c,
                        scope,
                        HistoryRead {
                            cut: HistoryCut::Fixed(baseline.history_head),
                            direction: HistoryDirection::Recent,
                            limit: 30,
                        },
                    )?;
                    assert_public_response(&page, &[FIRST, FINAL].concat());
                    assert_eq!(&page.items[..first.len()], &first);
                    let final_text = &page.items[FIRST.len() + 3];
                    assert_eq!(
                        crate::session::copy_target(c, scope, first[1].id())?,
                        Some(CopyTarget {
                            item_id: final_text.id(),
                            index: 0
                        })
                    );
                    Ok(())
                })
                .await
                .unwrap();
            result
        } else {
            run.await
        };
        assert_eq!(result.unwrap().1, ExecutionOutcome::Done);
        assert_eq!(effects.load(Ordering::Relaxed), 2);
    }
    assert_eq!(model.calls.load(Ordering::Relaxed), 3);
    store.close().await.unwrap();
    worker.join().unwrap();
}
