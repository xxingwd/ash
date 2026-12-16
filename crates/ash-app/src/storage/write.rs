//! Resolve SQLite writes on the serialized Store worker.
use super::{db, Result};
use crate::session_publication::{BranchScope, SessionCommit, SessionPublication};
use ash_core::{AppError, AshError};
use rusqlite::{Connection, Transaction};

pub(crate) enum WriteDecision<T> {
    Commit {
        value: T,
        publication: SessionCommit,
    },
    Rollback(T),
}

pub(super) fn rollback<T>(tx: Transaction<'_>, result: Result<T>) -> Result<T> {
    tx.rollback().map_err(|_| AppError::OutcomeUnknown)?;
    result
}

pub(super) fn commit_staged<T>(tx: Transaction<'_>, staged: Result<T>) -> Result<T> {
    // A statement or hook may already have ended the outer transaction.
    if tx.is_autocommit() {
        return Err(AppError::OutcomeUnknown.into());
    }
    let value = match staged {
        Ok(value) => value,
        Err(error) => return rollback(tx, Err(error)),
    };
    // Transaction::commit consumes the handle, hiding whether a failed
    // COMMIT left an active transaction that can still be rolled back.
    match tx.execute_batch("COMMIT") {
        Ok(()) => Ok(value),
        Err(error) if !tx.is_autocommit() => rollback(tx, Err(db(error))),
        Err(_) => Err(AppError::OutcomeUnknown.into()),
    }
}

/// Validate the proposed state before committing, then publish it on the same writer job.
pub(crate) fn write_session<T>(
    connection: &mut Connection,
    owner: &mut SessionPublication,
    stage: impl FnOnce(&Transaction<'_>, BranchScope) -> Result<WriteDecision<T>>,
) -> Result<T> {
    owner.check_valid()?;
    let tx = connection.transaction().map_err(db)?;
    let result = match stage(&tx, owner.scope()) {
        Ok(WriteDecision::Rollback(value)) => rollback(tx, Ok(value)),
        Ok(WriteDecision::Commit { value, publication }) => {
            let plan = owner.plan_commit(publication).map_err(AshError::from);
            commit_staged(tx, plan).map(|plan| {
                owner.publish(plan);
                value
            })
        }
        Err(error) => rollback(tx, Err(error)),
    };
    if matches!(result, Err(AshError::App(AppError::OutcomeUnknown))) {
        owner.invalidate();
    }
    result
}
