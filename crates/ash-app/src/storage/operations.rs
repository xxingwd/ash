//! Host operation acceptance ledger, not an execution scheduler.
use super::{db, decode, encode, Result, Store};
use crate::operations::{HostOperation, OperationReceipt};
use ash_core::{AppError, MessageRef};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(super) const SCHEMA: &str = include_str!("operations.sql");

pub(super) fn validate_source(c: &Connection, source: &MessageRef) -> Result<()> {
    if source.part_id.is_some() {
        return Err(AppError::Forbidden.into());
    }
    let valid = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE id=?1 AND session_id=?2 AND role='user')",
            params![source.message_id.to_string(), source.session_id.to_string()],
            |row| row.get::<_, bool>(0),
        )
        .map_err(db)?;
    if !valid {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}
pub(super) fn replay(
    c: &Connection,
    operation: &HostOperation,
) -> Result<Option<OperationReceipt>> {
    let saved = c.query_row(
        "SELECT request,receipt FROM host_operations WHERE owner_session=?1 AND operation_id=?2",
        params![operation.source.session_id.to_string(), operation.id.0.to_string()],
        |row| Ok((decode::<serde_json::Value>(row.get(0)?)?, decode::<OperationReceipt>(row.get(1)?)?))
    ).optional().map_err(db)?;
    match saved {
        Some((request, receipt)) if request == serde_json::to_value(operation).map_err(db)? => {
            Ok(Some(receipt))
        }
        Some(_) => Err(AppError::Conflict.into()),
        None => Ok(None),
    }
}
pub(super) fn record(
    tx: &Transaction<'_>,
    operation: &HostOperation,
    receipt: &OperationReceipt,
) -> Result<()> {
    validate_source(tx, &operation.source)?;
    tx.execute(
        "INSERT INTO host_operations(owner_session,operation_id,request,receipt) VALUES(?1,?2,?3,?4)",
        params![operation.source.session_id.to_string(), operation.id.0.to_string(), encode(operation)?, encode(receipt)?]
    ).map_err(db)?;
    Ok(())
}
impl Store {
    pub async fn validate_host_source(&self, source: MessageRef) -> Result<()> {
        self.call(move |c| validate_source(c, &source)).await
    }
    pub async fn replay_operation(
        &self,
        operation: HostOperation,
    ) -> Result<Option<OperationReceipt>> {
        self.call(move |c| replay(c, &operation)).await
    }
    pub async fn record_operation(
        &self,
        operation: HostOperation,
        receipt: OperationReceipt,
    ) -> Result<()> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            record(&tx, &operation, &receipt)?;
            tx.commit().map_err(db)
        })
        .await
    }
    pub async fn deliver_operation(
        &self,
        branch: ash_core::BranchId,
        id: ash_core::MessageId,
        task: crate::AgentTask,
        source: MessageRef,
        mode: ash_core::InputMode,
        operation: Option<HostOperation>,
    ) -> Result<(std::sync::Arc<ash_core::Message>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            if let Some(operation) = &operation {
                validate_source(&tx, &operation.source)?;
            }
            let result = super::submit_in(
                &tx,
                branch,
                id,
                task.input,
                ash_core::InputOrigin::Agent { source },
                None,
                mode,
            )?;
            if let Some(request) = task.request_id {
                super::bots::associate_task_in(&tx, result.0.id, request)?;
            }
            if let Some(operation) = &operation {
                record(
                    &tx,
                    operation,
                    &OperationReceipt::Input(crate::AgentReceipt {
                        agent_id: result.0.session_id,
                        message_id: result.0.id,
                    }),
                )?;
            }
            tx.commit().map_err(db)?;
            Ok((std::sync::Arc::new(result.0), result.1))
        })
        .await
    }
}
