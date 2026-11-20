//! Regression contracts against the canonical target tables, never legacy Message/Part wrappers.
use super::*;
use crate::operations::{HostAction, HostOperation, OperationReceipt};
use crate::storage::{bots, goals, requests, transactions as tx};
use crate::{AgentProfile, AgentTask, CreateAgent, GoalAction, OperationId, Project, Session};
use ash_core::{
    BranchId, InputMode, InvocationRef, Item, ItemBody, ItemId, ItemRef, MessageContent,
    MessageSource, Reference, SessionId, StopReason, TurnCursor, TurnId, TurnResult, Usage,
};
use rusqlite::Connection;

fn database() -> (Connection, Session) {
    let mut c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    let project = Project {
        id: ash_core::ProjectId::new(),
        directory: "/target-domain-fixture".into(),
        name: None,
        archived: false,
    };
    let id = SessionId::new();
    let owner = Session {
        id,
        project_id: project.id,
        parent_id: None,
        root_id: id,
        selected_branch_id: BranchId::new(),
        name: "root".into(),
        title: None,
        config: ash_agent::AgentConfig::new(ash_core::ModelId::new("fixture/model"), None, None),
        archived: false,
        revision: 0,
        origin: None,
        created_at: "created".into(),
        updated_at: "created".into(),
    };
    tx::initialize(&mut c, &project, &owner).unwrap();
    (c, owner)
}
fn submit(c: &mut Connection, owner: &Session, input: &str, source: MessageSource) -> Item {
    tx::submit(
        c,
        &tx::SubmissionRequest {
            branch_id: owner.selected_branch_id,
            item_id: ItemId::new(),
            turn_id: TurnId::new(),
            input: input.into(),
            source,
            mode: InputMode::Followup,
            reply_to: None,
            created_at: "submitted".into(),
        },
    )
    .unwrap()
}
fn request(owner: &Session, source: &Item) -> HostOperation {
    HostOperation {
        id: OperationId::new(),
        source: ItemRef {
            session_id: owner.id,
            item_id: source.id,
            content_index: None,
        },
        action: HostAction::Create(CreateAgent {
            name: "exact request".into(),
            input: "task".into(),
            profile: Some(AgentProfile::Review),
            request_id: None,
        }),
    }
}
fn child(owner: &Session) -> Session {
    let id = SessionId::new();
    Session {
        id,
        parent_id: Some(owner.id),
        root_id: owner.id,
        selected_branch_id: BranchId::new(),
        ..owner.clone()
    }
}
fn confirm_text(c: &mut Connection, turn: TurnId, position: u64, text: &str) -> Item {
    let execution = tx::get_turn(c, turn).unwrap();
    let item = Item {
        id: ItemId::new(),
        session_id: execution.session_id,
        turn_id: turn,
        position,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text { text: text.into() }],
            submission: None,
            reply_to: None,
        },
        provider: None,
    };
    tx::confirm(
        c,
        turn,
        &tx::Confirmation {
            expected_next_position: position,
            items: vec![item.clone()],
            consume: vec![],
            accept_initial: true,
            usage: Usage::default(),
        },
    )
    .unwrap();
    item
}

#[test]
fn host_creation_commits_real_input_and_ledger_atomically_and_replays_original_identity() {
    let (mut c, owner) = database();
    let source = submit(&mut c, &owner, "accepted host request", MessageSource::User);
    let operation = request(&owner, &source);
    let target = child(&owner);
    let initial = ItemId::from(operation.identity("input"));
    let creation = || requests::AgentCreation {
        source: Reference::Item {
            target: operation.source.clone(),
        },
        spec: serde_json::to_value(&operation.action).unwrap(),
        initial: (initial, "task".into()),
        request: None,
        operation: Some(operation.clone()),
        workspace: None,
    };
    c.execute_batch("CREATE TRIGGER reject_host_operation BEFORE INSERT ON host_operations BEGIN SELECT RAISE(ABORT,'injected'); END;").unwrap();
    {
        let transaction = c.transaction().unwrap();
        assert!(requests::create_in(&transaction, target.clone(), creation()).is_err());
    }
    assert_eq!(
        c.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    c.execute_batch("DROP TRIGGER reject_host_operation")
        .unwrap();
    let input = {
        let transaction = c.transaction().unwrap();
        let (_, input, fresh) =
            requests::create_in(&transaction, target.clone(), creation()).unwrap();
        assert!(fresh);
        transaction.commit().unwrap();
        input
    };
    assert_eq!(input.id, initial);
    assert_ne!(input.id.to_string(), input.turn_id.to_string());
    assert!(
        matches!(&input.body,ItemBody::Message {source:MessageSource::Agent {source:Reference::Item {target}},..} if target==&operation.source)
    );
    let Some(OperationReceipt::Input(receipt)) = replay(&c, &operation).unwrap() else {
        panic!("missing acceptance")
    };
    assert_eq!(receipt.agent_id, target.id);
    assert_eq!(receipt.input_item_id, input.id);
    let mut changed = operation.clone();
    changed.action = HostAction::Deliver {
        target: target.id,
        task: AgentTask {
            input: "task".into(),
            request_id: None,
        },
        mode: crate::operations::DeliveryMode::Inject,
    };
    assert!(matches!(
        replay(&c, &changed),
        Err(ash_core::AshError::App(AppError::Conflict))
    ));
    assert!(c.prepare("SELECT * FROM messages").is_err());
    assert!(c.prepare("SELECT * FROM message_parts").is_err());
}

#[test]
fn completed_goal_requires_confirmed_precise_references_not_invocation_provenance() {
    let (mut c, owner) = database();
    let input = submit(&mut c, &owner, "request", MessageSource::User);
    let pending = Reference::Item {
        target: ItemRef {
            session_id: owner.id,
            item_id: input.id,
            content_index: None,
        },
    };
    assert!(goals::evidence(&c, owner.id, &pending).is_err());
    tx::admit(
        &mut c,
        owner.selected_branch_id,
        tx::Admission::Queued,
        "started",
    )
    .unwrap();
    let output = confirm_text(&mut c, input.turn_id, 1, "confirmed fact");
    let invocation = Reference::Invocation {
        target: InvocationRef {
            session_id: owner.id,
            turn_id: input.turn_id,
            tool_item_id: ItemId::new(),
        },
    };
    assert!(matches!(
        goals::evidence(&c, owner.id, &invocation),
        Err(ash_core::AshError::App(AppError::Forbidden))
    ));
    let exact = Reference::Item {
        target: ItemRef {
            session_id: owner.id,
            item_id: output.id,
            content_index: Some(0),
        },
    };
    goals::evidence(&c, owner.id, &exact).unwrap();
    assert!(goals::evidence(
        &c,
        owner.id,
        &Reference::Item {
            target: ItemRef {
                session_id: owner.id,
                item_id: output.id,
                content_index: Some(1)
            }
        }
    )
    .is_err());
    assert!(goals::evidence(
        &c,
        owner.id,
        &Reference::Selection {
            session_id: owner.id,
            items: vec![output.id, ItemId::new()]
        }
    )
    .is_err());
    let record = goals::update(
        &mut c,
        owner.id,
        0,
        GoalAction::Create {
            content: "prove".into(),
        },
        None,
    )
    .unwrap();
    let record = goals::update(
        &mut c,
        owner.id,
        record.revision,
        GoalAction::Complete {
            claim: "done".into(),
            evidence: vec![exact.clone()],
        },
        Some(invocation),
    )
    .unwrap();
    assert!(
        matches!(record.goal.unwrap().state,crate::GoalState::Completed {evidence,..} if evidence==vec![exact])
    );
}

#[test]
fn goal_slice_preserves_the_exact_parent_prefix_after_switching_selection() {
    let (mut c, owner) = database();
    let initial = submit(&mut c, &owner, "request", MessageSource::User);
    tx::admit(
        &mut c,
        owner.selected_branch_id,
        tx::Admission::Queued,
        "started",
    )
    .unwrap();
    let prefix = confirm_text(&mut c, initial.turn_id, 1, "prefix");
    let suffix = confirm_text(
        &mut c,
        initial.turn_id,
        2,
        "not included in the cited slice",
    );
    tx::finish(
        &mut c,
        initial.turn_id,
        TurnResult::Stopped(StopReason::EndTurn),
        Usage::default(),
        "terminal",
    )
    .unwrap();
    tx::fork(
        &mut c,
        owner.id,
        BranchId::new(),
        Some(TurnCursor::ThroughItem {
            turn_id: initial.turn_id,
            item_id: prefix.id,
        }),
        serde_json::json!({"kind":"fork"}),
    )
    .unwrap();
    let slice = |cursor| Reference::Slice {
        session_id: owner.id,
        cursor,
    };
    goals::evidence(
        &c,
        owner.id,
        &slice(TurnCursor::ThroughItem {
            turn_id: initial.turn_id,
            item_id: prefix.id,
        }),
    )
    .unwrap();
    let frozen = ash_core::TurnHead::Fixed {
        cursor: TurnCursor::ThroughItem {
            turn_id: initial.turn_id,
            item_id: prefix.id,
        },
    };
    assert!(!goals::visible_cursor(
        &c,
        owner.id,
        frozen.clone(),
        TurnCursor::ThroughItem {
            turn_id: initial.turn_id,
            item_id: suffix.id
        }
    )
    .unwrap());
    assert!(!goals::visible_cursor(
        &c,
        owner.id,
        frozen,
        TurnCursor::EndOfTurn {
            turn_id: initial.turn_id
        }
    )
    .unwrap());
    let exact = slice(TurnCursor::ThroughItem {
        turn_id: initial.turn_id,
        item_id: prefix.id,
    });
    let record = goals::update(
        &mut c,
        owner.id,
        0,
        GoalAction::Create {
            content: "keep the proven prefix".into(),
        },
        None,
    )
    .unwrap();
    let record = goals::update(
        &mut c,
        owner.id,
        record.revision,
        GoalAction::Complete {
            claim: "prefix claim".into(),
            evidence: vec![exact.clone()],
        },
        None,
    )
    .unwrap();
    assert!(
        matches!(record.goal.unwrap().state,crate::GoalState::Completed {evidence,..} if evidence==vec![exact.clone()])
    );
    tx::fork(
        &mut c,
        owner.id,
        BranchId::new(),
        None,
        serde_json::json!({"kind":"empty selection"}),
    )
    .unwrap();
    // The selected branch is now empty, but another persisted fork still proves the slice.
    goals::evidence(&c, owner.id, &exact).unwrap();
    assert!(goals::evidence(
        &c,
        owner.id,
        &slice(TurnCursor::ThroughItem {
            turn_id: TurnId::new(),
            item_id: suffix.id
        })
    )
    .is_err());
    // A full original Turn can be a separate citation, but may never replace `exact` above.
    goals::evidence(
        &c,
        owner.id,
        &slice(TurnCursor::EndOfTurn {
            turn_id: initial.turn_id,
        }),
    )
    .unwrap();
}

#[test]
fn bot_request_requires_exact_channel_origin_and_explicit_initial_acceptance() {
    let (mut c, owner) = database();
    c.execute(
        "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,'{}')",
        [owner.id.to_string()],
    )
    .unwrap();
    let channel = crate::ChannelConfiguration {
        id: "local".into(),
        name: "local".into(),
        bot_id: owner.id,
        transport: crate::ChannelTransport::Local,
        conversation: "chat".into(),
        enabled: true,
    };
    bots::save_channel(&mut c, channel, None).unwrap();
    let incoming = crate::ChannelInput {
        external_id: "original".into(),
        conversation: "chat".into(),
        sender: "trusted".into(),
        reply_context: None,
        input: "do task".into(),
    };
    let (input, fresh) = bots::receive(&mut c, "local", incoming.clone()).unwrap();
    assert!(fresh);
    assert!(bots::validate_request_in(&c, owner.id, input.id).is_err());
    tx::admit(
        &mut c,
        owner.selected_branch_id,
        tx::Admission::Queued,
        "started",
    )
    .unwrap();
    tx::confirm(
        &mut c,
        input.turn_id,
        &tx::Confirmation {
            expected_next_position: 1,
            items: vec![],
            consume: vec![],
            accept_initial: false,
            usage: Usage::default(),
        },
    )
    .unwrap();
    assert!(bots::validate_request_in(&c, owner.id, input.id).is_err());
    tx::confirm(
        &mut c,
        input.turn_id,
        &tx::Confirmation {
            expected_next_position: 1,
            items: vec![],
            consume: vec![],
            accept_initial: true,
            usage: Usage::default(),
        },
    )
    .unwrap();
    bots::validate_request_in(&c, owner.id, input.id).unwrap();
    assert_eq!(
        bots::task_sources_in(&c, input.turn_id).unwrap(),
        vec![input.id]
    );
    let (replayed, fresh) = bots::receive(&mut c, "local", incoming).unwrap();
    assert!(!fresh);
    assert_eq!(replayed.id, input.id);
    let delivery = bots::enqueue_reply(
        &mut c,
        owner.id,
        "reply-1".into(),
        input.id,
        "response".into(),
    )
    .unwrap();
    assert_eq!(delivery.state, crate::DeliveryState::Pending);
    let (sending, _) = bots::claim_delivery(&mut c).unwrap().unwrap();
    assert_eq!(sending.attempts, 1);
    bots::recover(&mut c, "restart").unwrap();
    let unknown = bots::deliveries(&c, Some(owner.id))
        .unwrap()
        .into_iter()
        .find(|value| value.id == delivery.id)
        .unwrap();
    assert_eq!(unknown.state, crate::DeliveryState::Unknown);
    assert!(bots::claim_delivery(&mut c).unwrap().is_none());
    assert!(bots::retry_delivery(&mut c, delivery.id.clone()).is_err());
    assert_eq!(
        bots::retry_unknown_delivery(&mut c, delivery.id)
            .unwrap()
            .state,
        crate::DeliveryState::Pending
    );
}

#[test]
fn tool_creation_replay_uses_the_recorded_child_and_input_not_new_identity_derivations() {
    let (mut c, owner) = database();
    let source = submit(&mut c, &owner, "model task", MessageSource::User);
    tx::admit(
        &mut c,
        owner.selected_branch_id,
        tx::Admission::Queued,
        "started",
    )
    .unwrap();
    let invocation = InvocationRef {
        session_id: owner.id,
        turn_id: source.turn_id,
        tool_item_id: ItemId::new(),
    };
    let target = child(&owner);
    let first = ItemId::new();
    let spec =
        serde_json::json!({"name":"review","message":"task","profile":null,"request_id":null});
    let input = {
        let transaction = c.transaction().unwrap();
        let (_, input, fresh) = requests::create_in(
            &transaction,
            target.clone(),
            requests::AgentCreation {
                source: Reference::Invocation {
                    target: invocation.clone(),
                },
                spec: spec.clone(),
                initial: (first, "task".into()),
                request: None,
                operation: None,
                workspace: None,
            },
        )
        .unwrap();
        assert!(fresh);
        transaction.commit().unwrap();
        input
    };
    assert_ne!(input.id, invocation.tool_item_id);
    assert_ne!(input.id.to_string(), target.id.to_string());
    let source_json: String = c
        .query_row(
            "SELECT source FROM agent_creations WHERE session_id=?1",
            [target.id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<crate::storage::creation_source::CreationSource>(&source_json)
            .unwrap(),
        crate::storage::creation_source::CreationSource::Tool {
            invocation: invocation.clone()
        }
    );
    let transaction = c.transaction().unwrap();
    let (existing, replayed, fresh) = requests::create_in(
        &transaction,
        child(&owner),
        requests::AgentCreation {
            source: Reference::Invocation { target: invocation },
            spec,
            initial: (ItemId::new(), "task".into()),
            request: None,
            operation: None,
            workspace: None,
        },
    )
    .unwrap();
    assert!(!fresh);
    assert_eq!(existing.id, target.id);
    assert_eq!(replayed.id, input.id);
}

#[test]
fn child_terminal_and_parent_report_roll_back_together_without_double_publishing() {
    let (mut c, owner) = database();
    let source = submit(&mut c, &owner, "host request", MessageSource::User);
    let operation = request(&owner, &source);
    let target = child(&owner);
    let input = {
        let transaction = c.transaction().unwrap();
        let (_, input, _) = requests::create_in(
            &transaction,
            target.clone(),
            requests::AgentCreation {
                source: Reference::Item {
                    target: operation.source.clone(),
                },
                spec: serde_json::json!({"task":"report"}),
                initial: (ItemId::new(), "task".into()),
                request: None,
                operation: Some(operation),
                workspace: None,
            },
        )
        .unwrap();
        transaction.commit().unwrap();
        input
    };
    tx::admit(
        &mut c,
        target.selected_branch_id,
        tx::Admission::Queued,
        "started",
    )
    .unwrap();
    confirm_text(&mut c, input.turn_id, 1, "final child answer");
    c.execute_batch(&format!("CREATE TRIGGER reject_report BEFORE INSERT ON items WHEN NEW.session_id='{}' AND json_extract(NEW.body,'$.source.kind')='agent_finished' BEGIN SELECT RAISE(ABORT,'injected report failure'); END;",owner.id)).unwrap();
    {
        let transaction = c.transaction().unwrap();
        let finished = tx::finish_in(
            &transaction,
            input.turn_id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
            "terminal",
        )
        .unwrap();
        assert!(requests::finish_in(&transaction, &finished).is_err());
    }
    assert!(matches!(
        tx::get_turn(&c, input.turn_id).unwrap().state,
        ash_core::TurnState::Running { .. }
    ));
    c.execute_batch("DROP TRIGGER reject_report").unwrap();
    let report = {
        let transaction = c.transaction().unwrap();
        let finished = tx::finish_in(
            &transaction,
            input.turn_id,
            TurnResult::Stopped(StopReason::EndTurn),
            Usage::default(),
            "terminal",
        )
        .unwrap();
        let report = requests::finish_in(&transaction, &finished)
            .unwrap()
            .unwrap();
        let replay = requests::finish_in(&transaction, &finished)
            .unwrap()
            .unwrap();
        assert_eq!(report.id, replay.id);
        transaction.commit().unwrap();
        report
    };
    assert!(
        matches!(&report.body,ItemBody::Message {source:MessageSource::AgentFinished {execution,result:TurnResult::Stopped(StopReason::EndTurn)},content,..} if execution.turn_id==input.turn_id && execution.session_id==target.id && content==&vec![MessageContent::Text {text:"final child answer".into()}])
    );
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM items WHERE json_extract(body,'$.source.kind')='agent_finished'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn completion_report_preserves_mixed_tool_attachment_order_and_image_identity() {
    let (mut c, owner) = database();
    let source = submit(&mut c, &owner, "host request", MessageSource::User);
    let operation = request(&owner, &source);
    let target = child(&owner);
    let input = {
        let transaction = c.transaction().unwrap();
        let (_, input, _) = requests::create_in(
            &transaction,
            target.clone(),
            requests::AgentCreation {
                source: Reference::Item {
                    target: operation.source.clone(),
                },
                spec: serde_json::json!({"task":"attachments"}),
                initial: (ItemId::new(), "task".into()),
                request: None,
                operation: Some(operation),
                workspace: None,
            },
        )
        .unwrap();
        transaction.commit().unwrap();
        input
    };
    tx::admit(
        &mut c,
        target.selected_branch_id,
        tx::Admission::Queued,
        "started",
    )
    .unwrap();
    let attachments = vec![
        ash_core::Content::Text("first attachment".into()),
        ash_core::Content::Image {
            media_type: "image/png".into(),
            data: vec![1, 2, 3].into(),
        },
        ash_core::Content::Text("last attachment".into()),
    ];
    let tool = Item {
        id: ItemId::new(),
        session_id: target.id,
        turn_id: input.turn_id,
        position: 1,
        body: ItemBody::Tool {
            call_id: ash_core::ToolCallId::from_provider("output"),
            name: "read".into(),
            preview: Box::default(),
            progress: ash_core::ToolProgress::Finished {
                input: serde_json::json!({"path":"attachment.png"}),
                result: Ok(ash_core::ToolOutput::with_attachments(
                    "not copied into the report",
                    attachments,
                )),
            },
        },
        provider: None,
    };
    let final_text = Item {
        id: ItemId::new(),
        session_id: target.id,
        turn_id: input.turn_id,
        position: 2,
        body: ItemBody::Message {
            source: MessageSource::Assistant,
            content: vec![MessageContent::Text {
                text: "final".into(),
            }],
            submission: None,
            reply_to: None,
        },
        provider: None,
    };
    tx::confirm(
        &mut c,
        input.turn_id,
        &tx::Confirmation {
            expected_next_position: 1,
            items: vec![tool, final_text],
            consume: vec![],
            accept_initial: true,
            usage: Usage::default(),
        },
    )
    .unwrap();
    let transaction = c.transaction().unwrap();
    let finished = tx::finish_in(
        &transaction,
        input.turn_id,
        TurnResult::Yielded,
        Usage::default(),
        "terminal",
    )
    .unwrap();
    let report = requests::finish_in(&transaction, &finished)
        .unwrap()
        .unwrap();
    let ItemBody::Message { content, .. } = report.body else {
        panic!("report is not a Message Item")
    };
    assert_eq!(
        content,
        vec![
            MessageContent::Text {
                text: "final".into()
            },
            MessageContent::Text {
                text: "first attachment".into()
            },
            MessageContent::Image {
                media_type: "image/png".into(),
                data: vec![1, 2, 3].into(),
                alt: None
            },
            MessageContent::Text {
                text: "last attachment".into()
            }
        ]
    );
    transaction.commit().unwrap();
}
