//! Host operation acceptance ledger, not an execution scheduler.
use super::{db, decode, encode, Result, Store};
use crate::operations::{HostOperation, OperationReceipt};
use ash_core::{AppError, ItemId, ItemRef, MessageSource, Reference, TurnId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(super) fn validate_source(c: &Connection, source: &ItemRef) -> Result<()> {
    if source.content_index.is_some() {
        return Err(AppError::Forbidden.into());
    }
    let accepted=c.query_row(
        "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1 AND session_id=?2 AND kind='message'
         AND json_type(body,'$.submission')='object' AND json_extract(body,'$.source.kind')!='assistant')",
        params![source.item_id.to_string(),source.session_id.to_string()],|row|row.get::<_,bool>(0),
    ).map_err(db)?;
    if !accepted {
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
    pub async fn validate_host_source(&self, source: ItemRef) -> Result<()> {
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
        id: ItemId,
        task: crate::AgentTask,
        source: Reference,
        mode: ash_core::InputMode,
        operation: Option<HostOperation>,
    ) -> Result<(std::sync::Arc<ash_core::Item>, bool)> {
        self.call(move |c| {
            let tx = c.transaction().map_err(db)?;
            if let Some(operation) = &operation {
                validate_source(&tx, &operation.source)?;
            }
            let fresh = !tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE id=?1)",
                    [id.to_string()],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(db)?;
            let input = super::transactions::submit_in(
                &tx,
                &super::transactions::SubmissionRequest {
                    branch_id: branch,
                    item_id: id,
                    turn_id: TurnId::new(),
                    input: task.input,
                    source: MessageSource::Agent { source },
                    mode,
                    reply_to: None,
                    created_at: super::now(),
                },
            )?;
            if let Some(request) = task.request_id {
                super::bots::associate_task_in(&tx, input.id, request)?;
            }
            if let Some(operation) = &operation {
                record(
                    &tx,
                    operation,
                    &OperationReceipt::Input(crate::AgentReceipt {
                        agent_id: input.session_id,
                        input_item_id: input.id,
                    }),
                )?;
            }
            tx.commit().map_err(db)?;
            Ok((std::sync::Arc::new(input), fresh))
        })
        .await
    }
}

#[cfg(test)]
#[path = "target_domain_tests.rs"]
mod target_tests;
