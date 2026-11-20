//! Real schema27 facts must retain branch and acceptance identities through target storage.
use super::{fixture::SourceFixture, inspect, tests::facts, InspectionError};
use crate::legacy::{InputOrigin, MessageRef};
use crate::{
    operation_migration::{source_identity, SourceAgentReceipt, SourceReceipt},
    operations::{AgentTask, DeliveryMode, HostAction, HostOperation, OperationReceipt},
    OperationId,
};
use ash_core::{BranchId, ItemId, MessageId, ProviderBoundary, TurnId};

#[tokio::test]
async fn a_running_provider_floor_and_original_branch_metadata_roundtrip_without_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(dir.path());
    let session = store.root;
    let branch = store.branch;
    let trigger = MessageId::new();
    let execution = MessageId::new();
    store.queued(
        session,
        branch,
        trigger,
        1,
        "private original input",
        InputOrigin::User,
    );
    store.start(session, branch, trigger, execution);
    let changed = ash_agent::AgentConfig::new(ash_core::ModelId::new("changed/model"), None, None);
    store
        .db
        .execute(
            "UPDATE sessions SET config=?2,revision=revision+1 WHERE id=?1",
            rusqlite::params![
                session.to_string(),
                serde_json::to_string(&changed).unwrap()
            ],
        )
        .unwrap();
    store
        .db
        .execute(
            "UPDATE branches SET provider_floor=1 WHERE id=?1",
            [branch.to_string()],
        )
        .unwrap();
    store.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![ash_core::PartId::new().to_string(),execution.to_string(),serde_json::json!({"kind":"text","text":"private later confirmation"}).to_string()]).unwrap();
    drop(store);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert_eq!(report.target_branches, 1);
    assert_eq!(report.running_turns, 1);
    assert!(report.target_storage_verified);
    crate::storage::inspect_snapshot(dir.path(), |snapshot| {
        let converted = crate::turn_migration::convert(&snapshot.messages, &snapshot.branches)
            .map_err(|_| InspectionError::Conversion)?;
        let branches = crate::branch_migration::convert(
            &snapshot.branches,
            &snapshot.branch_metadata,
            &snapshot.messages,
            &snapshot.message_metadata,
            &converted,
        )
        .map_err(|_| InspectionError::Conversion)?;
        assert_eq!(
            branches[0].provider_floor,
            Some(ProviderBoundary::ThroughTurn {
                turn_id: TurnId::from(uuid::Uuid::from(execution))
            })
        );
        assert_eq!(branches[0].request, snapshot.branch_metadata[0].request);
        assert_eq!(branches[0].next_queue.0, 2);
        Ok(())
    })
    .unwrap();
    assert_eq!(facts(dir.path()), before);
}

#[tokio::test]
async fn consumed_delivery_and_interrupt_receipts_keep_stable_acceptance_without_replaying_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(dir.path());
    let owner = store.root;
    let owner_branch = store.branch;
    let child = ash_core::SessionId::new();
    let child_branch = BranchId::new();
    store.session(child, Some(owner), owner, child_branch, None);
    let source_id = MessageId::new();
    store.queued(
        owner,
        owner_branch,
        source_id,
        1,
        "PRIVATE_SOURCE",
        InputOrigin::User,
    );
    let source = MessageRef {
        session_id: owner,
        message_id: source_id,
        part_id: None,
    };
    let task = AgentTask {
        input: "PRIVATE_DELIVERY".into(),
        request_id: None,
    };
    let operation = HostOperation {
        id: OperationId::new(),
        source: source.clone(),
        action: HostAction::Deliver {
            target: child,
            task: task.clone(),
            mode: DeliveryMode::Followup,
        },
    };
    let input_id = MessageId::from(source_identity(&operation, "input"));
    store.queued(
        child,
        child_branch,
        input_id,
        1,
        "PRIVATE_DELIVERY",
        InputOrigin::Agent {
            source: source.clone(),
        },
    );
    let receipt = SourceReceipt::Input(SourceAgentReceipt {
        agent_id: child,
        message_id: input_id,
    });
    store.db.execute("INSERT INTO host_operations(owner_session,operation_id,request,receipt) VALUES(?1,?2,?3,?4)",rusqlite::params![owner.to_string(),operation.id.0.to_string(),serde_json::to_string(&operation).unwrap(),serde_json::to_string(&receipt).unwrap()]).unwrap();
    let execution = MessageId::new();
    store.start(child, child_branch, input_id, execution);
    store.db.execute("INSERT INTO message_parts(id,message_id,position,kind,payload) VALUES(?1,?2,0,'text',?3)",rusqlite::params![ash_core::PartId::new().to_string(),execution.to_string(),serde_json::json!({"kind":"text","text":"PRIVATE_CONFIRMED_OUTPUT"}).to_string()]).unwrap();
    store.finish(execution);
    let interruption: HostOperation<MessageRef, MessageId> = HostOperation {
        id: OperationId::new(),
        source,
        action: HostAction::Interrupt { target: child },
    };
    let interrupt_receipt = SourceReceipt::Interrupted {
        target: child,
        execution: Some(execution),
    };
    store.db.execute("INSERT INTO host_operations(owner_session,operation_id,request,receipt) VALUES(?1,?2,?3,?4)",rusqlite::params![owner.to_string(),interruption.id.0.to_string(),serde_json::to_string(&interruption).unwrap(),serde_json::to_string(&interrupt_receipt).unwrap()]).unwrap();
    let original: String = store
        .db
        .query_row(
            "SELECT receipt FROM host_operations WHERE owner_session=?1 AND operation_id=?2",
            rusqlite::params![owner.to_string(), operation.id.0.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<SourceReceipt>(&original).unwrap(),
        receipt
    );
    let queued: i64 = store
        .db
        .query_row(
            "SELECT count(*) FROM messages WHERE session_id=?1 AND delivery_kind='queued'",
            [owner.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    drop(store);
    let before = facts(dir.path());
    let report = inspect(dir.path()).unwrap();
    assert_eq!(report.converted_host_operations, 2);
    assert_eq!(report.target_branches, 2);
    assert!(report.target_storage_verified);
    assert!(!report
        .unconverted_domains
        .iter()
        .any(|domain| domain.domain == "host_operations"));
    assert!(!serde_json::to_string(&report).unwrap().contains("PRIVATE_"));
    crate::storage::inspect_snapshot(dir.path(),|snapshot| {
        let converted=crate::turn_migration::convert(&snapshot.messages,&snapshot.branches).map_err(|_| InspectionError::Conversion)?;
        let operations=crate::operation_migration::convert(snapshot.operations,&snapshot.foundation.sessions,&snapshot.messages,&converted).map_err(|_| InspectionError::Conversion)?;
        let input=operations.iter().find(|row| row.operation_id==operation.id).unwrap();
        assert!(matches!(&input.receipt,OperationReceipt::Input(receipt) if receipt.input_item_id==ItemId::from(uuid::Uuid::from(input_id))));
        let interrupted=operations.iter().find(|row| row.operation_id==interruption.id).unwrap();
        assert!(matches!(&interrupted.receipt,OperationReceipt::Interrupted {execution:Some(target),..} if target.turn_id==TurnId::from(uuid::Uuid::from(execution))));
        Ok(())
    }).unwrap();
    assert_eq!(facts(dir.path()), before);
    let reopened = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    let after: i64 = reopened
        .query_row(
            "SELECT count(*) FROM messages WHERE session_id=?1 AND delivery_kind='queued'",
            [owner.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(after, queued);
    let replay: String = reopened
        .query_row(
            "SELECT receipt FROM host_operations WHERE owner_session=?1 AND operation_id=?2",
            rusqlite::params![owner.to_string(), operation.id.0.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(replay, original);
}

#[tokio::test]
async fn ignored_acceptance_request_fields_are_rejected_without_rewriting_the_source_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let store = SourceFixture::new(dir.path());
    let owner = store.root;
    let child = ash_core::SessionId::new();
    store.session(child, Some(owner), owner, BranchId::new(), None);
    let source_id = MessageId::new();
    store.queued(
        owner,
        store.branch,
        source_id,
        1,
        "source",
        InputOrigin::User,
    );
    let operation: HostOperation<MessageRef, MessageId> = HostOperation {
        id: OperationId::new(),
        source: MessageRef {
            session_id: owner,
            message_id: source_id,
            part_id: None,
        },
        action: HostAction::Interrupt { target: child },
    };
    let receipt = SourceReceipt::Interrupted {
        target: child,
        execution: None,
    };
    store.db.execute("INSERT INTO host_operations(owner_session,operation_id,request,receipt) VALUES(?1,?2,?3,?4)",rusqlite::params![owner.to_string(),operation.id.0.to_string(),serde_json::to_string(&operation).unwrap(),serde_json::to_string(&receipt).unwrap()]).unwrap();
    drop(store);
    let c = rusqlite::Connection::open(dir.path().join("ash.sqlite3")).unwrap();
    c.execute("UPDATE host_operations SET request=json_set(request,'$.ignored_private_field','DO_NOT_LOG_THIS')",[]).unwrap();
    drop(c);
    let before = facts(dir.path());
    let error = inspect(dir.path()).unwrap_err();
    assert_eq!(error, InspectionError::Facts);
    assert!(!error.to_string().contains("DO_NOT_LOG_THIS"));
    assert_eq!(facts(dir.path()), before);
}
