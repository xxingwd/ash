use crate::session_publication::SummaryPhase;
use crate::storage::session::*;
use crate::storage::{encode, get_session};
use ash_core::{ModelId, ModelItem, ProviderData, SessionId, ToolCallId, ToolOutput};
use serde_json::json;

#[test]
fn live_compaction_replays_exact_provider_tailed_cut_and_its_copy() {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    crate::storage::database::initialize(&c).unwrap();
    let scope = BranchScope {
        session_id: SessionId::from(Uuid::from_u128(1)),
        branch_id: BranchId::from(Uuid::from_u128(2)),
    };
    let project = Uuid::from_u128(3).to_string();
    let route = "fixture/model";
    let config = ash_agent::AgentConfig::new(ModelId::new(route), None, None);
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO projects(id,directory) VALUES (?1,'/fixture-only')",
        [&project],
    )
    .unwrap();
    tx.execute("INSERT INTO sessions(id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at,usage)
        VALUES (?1,?2,?1,?3,'fixture',?4,?5,?5,?6)", params![scope.session_id.to_string(), project, scope.branch_id.to_string(), encode(&config).unwrap(), "2026-01-01T00:00:00Z", encode(&Usage::default()).unwrap()]).unwrap();
    tx.execute(
        "INSERT INTO branches(id,session_id) VALUES (?1,?2)",
        params![scope.branch_id.to_string(), scope.session_id.to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO session_workspaces(session_id,project_id) VALUES (?1,?2)",
        params![scope.session_id.to_string(), project],
    )
    .unwrap();
    tx.commit().unwrap();

    let item = |key| ItemId::from(Uuid::from_u128(key));
    let mut owner = SessionOwner::load(&mut c, scope).unwrap();
    owner
        .send_text(
            &mut c,
            scope,
            item(10),
            ash_core::InputMode::Followup,
            "original accepted input",
        )
        .unwrap();
    let (execution, claimed, _, _) = owner.start_execution(&mut c, scope, item(10)).unwrap();
    owner
        .accept_engine_input(&mut c, execution, claimed.position)
        .unwrap();
    owner
        .start_tool(
            &mut c,
            execution,
            crate::session::ToolStart {
                id: item(11),
                parent_tool_id: None,
                call_id: ToolCallId::from_provider("exact-call"),
                name: "add".into(),
                preview: "".into(),
            },
        )
        .unwrap();
    owner
        .run_tool(execution, item(11), json!({"a":1,"b":2}))
        .unwrap();
    owner
        .confirm_tool_response(
            &mut c,
            execution,
            &[CompletedTool::success(
                item(11),
                ToolOutput::from("covered tool output"),
            )],
            Some(ProviderResponse {
                usage_delta: Default::default(),
                id: item(12),
                reset: false,
                ends_response: true,
                budget: None,
                atoms: vec![ProviderAtom {
                    after: 0,
                    data: ProviderData {
                        tools_hash: None,
                        route: route.into(),
                        protocol: "fixture".into(),
                        model: "wire".into(),
                        data: json!("private fixture atom"),
                    },
                }],
            }),
        )
        .unwrap();
    let head = branch(&c, scope).unwrap();
    let covered = head.head.unwrap();
    let through = head.history_head.unwrap();
    assert_ne!(through, covered.position);
    owner
        .start_live_compaction(&mut c, execution, item(13), covered, through)
        .unwrap();
    assert_eq!(
        owner
            .finish_live_compaction(
                &mut c,
                execution,
                compaction::LiveCompletion::Finished {
                    text: "active handoff".into(),
                    values: vec![],
                    system: ash_core::render_system(&[]),
                }
            )
            .unwrap(),
        SummaryPhase::Finished
    );
    owner
        .start_assistant_text(&mut c, execution, item(14), "answer after handoff")
        .unwrap();
    owner
        .settle_assistant_text(&mut c, execution, item(14), "answer after handoff".len())
        .unwrap();
    owner
        .finish(&mut c, execution, ExecutionOutcome::Done)
        .unwrap();
    drop(owner);
    SessionOwner::load(&mut c, scope).unwrap();

    let verify = |c: &Connection, scope| {
        let head = branch(c, scope).unwrap().head;
        let ctx = model_history::project(c, scope, head, &Input::user("next")).unwrap();
        assert_eq!(ctx.summary(), Some("active handoff"));
        let [(input, output)] = ctx.history() else {
            panic!("expected only the post-summary exchange")
        };
        assert_eq!(input.as_ref(), &ModelContext::continuation_input());
        assert!(matches!(output.as_slice(), [text, end]
            if text.as_ref() == &ModelItem::Text("answer after handoff".into())
                && end.as_ref() == &ModelItem::ResponseEnd));
    };
    verify(&c, scope);

    let tx = c.transaction().unwrap();
    let original = get_session(&tx, scope.session_id).unwrap();
    let copied = session_copy::copy_in(
        &tx,
        &original,
        SessionId::from(Uuid::from_u128(4)),
        None,
        || Ok(()),
    )
    .unwrap()
    .unwrap();
    verify(&tx, copied);
    let (copied_span, copied_through) = tx
        .query_row(
            "SELECT json_extract(body,'$.covered.span'),json_extract(body,'$.through') FROM items
        WHERE session_id=?1 AND kind='summary'",
            [copied.session_id.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_ne!(copied_span, covered.span.to_string());
    assert_eq!(copied_through, integer(through.get()).unwrap());
    assert!(!tx
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    tx.rollback().unwrap();
}
