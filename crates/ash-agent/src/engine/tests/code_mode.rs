use super::*;
use crate::ToolMode;

fn script_runner<'a>(
    model: &'a dyn ModelClient,
    tool: Arc<dyn ash_core::Tool>,
    mode: ToolMode,
) -> (Runner<'a>, TestReceiver) {
    let (mut runner, receiver) = batch_runner(model, tool, CancellationToken::new());
    runner.agent = runner.agent.with_tool_mode(mode);
    runner.state.capabilities = Capabilities::new(&runner.agent);
    (runner, receiver)
}

fn model() -> Fake {
    Fake {
        calls: AtomicUsize::new(0).into(),
        duplicate: false,
    }
}

async fn exec(executor: &ToolExecutor<'_>, code: &str) -> Result<ToolOutput, String> {
    direct_call(executor, "exec", serde_json::json!({ "code": code }))
        .await
        .tool_call()
        .unwrap()
        .result
}

#[tokio::test]
async fn exec_rejects_missing_or_extra_arguments_before_starting_children() {
    let model = model();
    let (runner, _events) = script_runner(
        &model,
        ash_core::define_tool("probe", "test", |_, _: ()| async { Ok("ok") }).unwrap(),
        ToolMode::CodeModeOnly,
    );
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    for args in [
        serde_json::json!({}),
        serde_json::json!({"code": "await tools.probe(null)", "extra": true}),
    ] {
        let call = direct_call(&executor, "exec", args)
            .await
            .tool_call()
            .unwrap();
        assert!(call.result.unwrap_err().contains("invalid exec arguments"));
    }
    assert!(executor.into_children().unwrap().is_empty());
}

#[tokio::test]
async fn code_only_rejects_direct_invocation_and_discovers_selected_mcp_targets() {
    let model = model();
    let (mut runner, _events) = script_runner(
        &model,
        ash_core::define_tool("local", "test", |_, _: ()| async { Ok("ok") }).unwrap(),
        ToolMode::CodeModeOnly,
    );
    runner
        .state
        .capabilities
        .refresh(
            &runner.agent,
            vec![(
                "remote".into(),
                ash_core::ToolContribution {
                    tools: vec![Arc::new(McpPolicyProbe {
                        timeout: ToolTimeout::Disabled,
                    })],
                    policy: ash_core::ToolPolicy::Mcp,
                },
            )],
            &Default::default(),
        )
        .unwrap();
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    assert!(direct_call(&executor, "local", serde_json::Value::Null)
        .await
        .tool_call()
        .unwrap()
        .result
        .is_err());
    let result = exec(
        &executor,
        r#"
        text(ALL_TOOLS.map(t => t.name))
        text((await tools.remote_policy({value: 42})).text)
    "#,
    )
    .await
    .unwrap();
    assert_eq!(result.text, "[\"local\",\"remote_policy\"]\ntrue");
    assert_eq!(executor.into_children().unwrap().len(), 1);
}

#[tokio::test]
async fn mixed_mode_runs_parallel_tools_and_reports_child_failures() {
    let model = model();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let tool = ash_core::define_tool("probe", "synchronize", move |_, n: u32| {
        let barrier = barrier.clone();
        async move {
            if n == 0 {
                return Err(ToolError::Execution("probe failed".into()));
            }
            barrier.wait().await;
            Ok(n.to_string())
        }
    })
    .unwrap();
    let (runner, _events) = script_runner(&model, tool, ToolMode::CodeMode);
    let names: Vec<_> = runner
        .state
        .capabilities
        .definitions(Caller::Model)
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["probe", "exec"]);
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        exec(
            &executor,
            r#"
        const results = await Promise.all([tools.probe(1), tools.probe(2)])
        text(results.map(r => r.text))
        try { await tools.probe(0) } catch (err) { text(err.message) }
    "#,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.text, "[\"1\",\"2\"]\nprobe failed");
    let children = executor.into_children().unwrap();
    assert_eq!(children.len(), 3);
    assert!(children.iter().all(|p| p.is_confirmable()
        && p.parent_tool_id == children[0].parent_tool_id
        && p.model_items("", "", "").is_empty()));
    assert!(children[2].tool_call().unwrap().result.is_err());
}

#[tokio::test]
async fn cancelling_pending_script_finishes_children_and_interrupts_cpu_work() {
    for code in [
        "await tools.block({})",
        "while(true) {}",
        "for (;;) await 0",
    ] {
        let model = model();
        let started = Arc::new(tokio::sync::Notify::new());
        let signal = started.clone();
        let tool = ash_core::define_tool("block", "wait", move |_, _: serde_json::Value| {
            signal.notify_one();
            std::future::pending::<Result<String, ToolError>>()
        })
        .unwrap();
        let (runner, _events) = script_runner(&model, tool, ToolMode::CodeMode);
        let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
        let cancel = async {
            if code.starts_with("await") {
                started.notified().await;
            } else {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
            runner.cancellation.cancel();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(exec(&executor, code), cancel)
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), ToolError::Cancelled.to_string());
        let children = executor.into_children().unwrap();
        assert_eq!(children.len(), usize::from(code.starts_with("await")));
        for child in children {
            assert_eq!(
                child.tool_call().unwrap().result.unwrap_err(),
                ToolError::Cancelled.to_string()
            );
        }
    }
}

#[tokio::test]
async fn rejects_reserved_names_and_invalid_scripts_without_poisoning_next_runtime() {
    let model = model();
    let tool = ash_core::define_tool("exec", "collision", |_, _: ()| async { Ok("no") }).unwrap();
    let (mut runner, _events) = script_runner(&model, tool, ToolMode::CodeMode);
    assert!(runner
        .state
        .capabilities
        .refresh(&runner.agent, vec![], &Default::default())
        .is_err());
    let tool = ash_core::define_tool("local", "test", |_, _: ()| async { Ok("ok") }).unwrap();
    let (runner, _events) = script_runner(&model, tool, ToolMode::CodeMode);
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    for code in [
        "syntax error",
        "tools.local(null)",
        "new ArrayBuffer(64 * 1024 * 1024)",
        "await tools.local('x'.repeat(1024 * 1024))",
        "await new Promise(() => {})",
        "text('a'.repeat(65537))",
        "await tools.unknown()",
        "globalThis.secret = 1; throw new Error('bad')",
    ] {
        assert!(exec(&executor, code).await.is_err(), "{code}");
    }
    assert_eq!(
        exec(
            &executor,
            "text([typeof secret, typeof process, typeof require])"
        )
        .await
        .unwrap()
        .text,
        r#"["undefined","undefined","undefined"]"#
    );
}

#[tokio::test]
async fn direct_and_script_calls_share_custom_previews_and_final_changes() {
    let model = model();
    let tool = ash_core::define_tool_with_options(
        "change",
        "test",
        ash_core::ToolOptions::with_preview(|input| {
            ash_core::ToolPreview::fields(input, &["path"])
        }),
        |_, _: serde_json::Value| async {
            Ok(ToolOutput {
                changes: Some(ash_core::LineChanges {
                    additions: 2,
                    deletions: 1,
                }),
                ..Default::default()
            })
        },
    )
    .unwrap();
    let (runner, _events) = script_runner(&model, tool, ToolMode::CodeMode);
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    let direct = direct_call(
        &executor,
        "change",
        serde_json::json!({"path":"one", "private":"hidden"}),
    )
    .await;
    exec(
        &executor,
        "await tools.change({path:'one', private:'hidden'})",
    )
    .await
    .unwrap();
    let nested = executor.into_children().unwrap();
    assert_eq!(nested.len(), 1);
    for part in [&direct, &nested[0]] {
        let Some(ash_core::ItemBody::Tool { preview, .. }) = part.body.output() else {
            panic!("expected tool")
        };
        assert_eq!(preview.summary(), "one · +2 −1");
    }
}

#[tokio::test]
async fn script_failure_cancels_only_its_pending_children_and_keeps_call_order() {
    let model = model();
    let started = Arc::new(tokio::sync::Notify::new());
    let tool = ash_core::define_tool("probe", "test", move |_, block: bool| {
        let started = started.clone();
        async move {
            if block {
                started.notify_one();
                std::future::pending::<()>().await;
            }
            started.notified().await;
            Ok("ready")
        }
    })
    .unwrap();
    let (runner, _events) = script_runner(&model, tool, ToolMode::CodeMode);
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        exec(
            &executor,
            r#"
        const pending = tools.probe(true)
        await tools.probe(false)
        throw new Error('stop script')
    "#,
        ),
    )
    .await
    .unwrap();
    assert!(result.unwrap_err().contains("stop script"));
    assert!(!runner.cancellation.is_cancelled());
    assert_eq!(exec(&executor, "text('next')").await.unwrap().text, "next");
    let children = executor.into_children().unwrap();
    assert_eq!(children.len(), 2);
    let first = children[0].tool_call().unwrap();
    assert_eq!(first.arguments, serde_json::json!(true));
    assert_eq!(first.result.unwrap_err(), ToolError::Cancelled.to_string());
    let second = children[1].tool_call().unwrap();
    assert_eq!(second.arguments, serde_json::json!(false));
    assert_eq!(second.result.unwrap().text, "ready");
}

#[tokio::test]
async fn script_receives_only_explicitly_structured_results_as_json_values() {
    let model = model();
    let probe = ash_core::define_tool("probe", "test", |_, structured: bool| async move {
        if structured {
            ToolOutput::json(&serde_json::json!({"exit_code":7,"output":"done"}))
        } else {
            Ok(ToolOutput::from(r#"{"exit_code":7}"#))
        }
    })
    .unwrap();
    let (runner, _events) = script_runner(&model, probe, ToolMode::CodeMode);
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    let result = exec(
        &executor,
        r#"
        const a = await tools.probe(true)
        const b = await tools.probe(false)
        text([a.exit_code, a.output, b.text])
    "#,
    )
    .await
    .unwrap();
    assert_eq!(result.text, r#"[7,"done","{\"exit_code\":7}"]"#);
    let children = executor.into_children().unwrap();
    let recorded = children[0].tool_call().unwrap().result.unwrap();
    assert_eq!(recorded.text, r#"{"exit_code":7,"output":"done"}"#);
    assert_eq!(
        serde_json::to_value(recorded).unwrap(),
        serde_json::json!({
            "text":r#"{"exit_code":7,"output":"done"}"#,"attachments":[]
        })
    );
}

#[tokio::test]
async fn shared_values_are_cloned_and_images_are_explicit_outputs() {
    let model = model();
    let (runner, _events) = script_runner(
        &model,
        ash_core::define_tool("probe", "test", |_, _: ()| async { Ok("ok") }).unwrap(),
        ToolMode::CodeModeOnly,
    );
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    let output = exec(
        &executor,
        r#"
        store("key", { items: [1,2] })
        load("key").items.push(3)
        image("data:image/png;base64,AQID")
        text("kept")
        exit()
        text("unreachable")
    "#,
    )
    .await
    .unwrap();
    assert_eq!(output.text, "kept");
    assert!(
        matches!(&output.attachments[..],[ash_core::Content::Image{media_type,data}] if media_type=="image/png" && data.as_ref()==[1,2,3])
    );
    let value = exec(&executor, "text([load('key'),typeof load('missing')])")
        .await
        .unwrap();
    assert_eq!(value.text, r#"[{"items":[1,2]},"undefined"]"#);
    for code in [
        "image('https://example.com')",
        "image('data:text/plain;base64,AQID')",
        "store('bad', undefined)",
        "notify('')",
    ] {
        assert!(exec(&executor, code).await.is_err(), "{code}");
    }
}

#[tokio::test]
async fn background_error_is_delivered_separately_from_the_foreground_result() {
    let model = model();
    let (mut runner, mut events) = script_runner(
        &model,
        ash_core::define_tool("probe", "test", |_, _: ()| async { Ok("ok") }).unwrap(),
        ToolMode::CodeModeOnly,
    );
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    let result = exec(
        &executor,
        "background(async()=>{throw new Error('background error')}); background(()=>text('after error')); text('foreground')",
    )
    .await
    .unwrap();
    assert_eq!(result.text, "foreground");
    runner
        .background
        .get_mut()
        .join_next()
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut messages = Vec::new();
    while let Ok(event) = events.receiver.try_recv() {
        if let EngineEvent::Script { input, .. } = event {
            messages.push(input.text());
        }
    }
    assert_eq!(messages.len(), 2);
    assert!(messages[0].contains("background error"));
    assert!(messages[1].contains("after error"));
}

#[tokio::test]
async fn cancelling_a_background_call_releases_the_script_without_a_success_message() {
    let model = model();
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    let tool = ash_core::define_tool("block", "wait", move |_, _: serde_json::Value| {
        signal.notify_one();
        std::future::pending::<Result<String, ToolError>>()
    })
    .unwrap();
    let (mut runner, mut events) = script_runner(&model, tool, ToolMode::CodeModeOnly);
    let executor = ToolExecutor::new(&runner, &runner.state.capabilities);
    exec(
        &executor,
        "background(async () => { await tools.block({}); text('unexpected') })",
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .unwrap();
    runner.cancellation.cancel();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        runner.background.get_mut().join_next(),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(matches!(result, Err(AshError::Cancelled)));
    while let Ok(event) = events.receiver.try_recv() {
        assert!(!matches!(event, EngineEvent::Script { .. }));
    }
}
