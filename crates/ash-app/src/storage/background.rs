//! Writer-ordered projection of host-owned work; no task body reaches SQLite.
use super::{collaboration, db, dispatch, session, session_access, Result, Store};
use crate::{
    background::BackgroundTask,
    session_publication::{BranchScope, ExecutionId, TaskPhase},
};
use ash_core::{AppError, ItemId, SessionId};
use std::{collections::HashSet, sync::Arc};
use uuid::Uuid;

impl Store {
    pub(crate) async fn admit_background(
        &self,
        scope: BranchScope,
        route: Arc<str>,
        title: String,
        saturated: HashSet<SessionId>,
        origin: Option<(ExecutionId, ItemId)>,
    ) -> Result<BackgroundTask> {
        let policy = route.clone();
        self.read_session(
            scope.session_id,
            Some(scope.branch_id),
            route,
            move |c, owner, session, stopping| {
                if stopping
                    || dispatch::state(c, session.id)?.is_paused()
                    || saturated.contains(&session.root_id)
                {
                    return Err(AppError::Busy.into());
                }
                let authorized = if session.parent_id.is_some() {
                    collaboration::eligible_member(c, &session, &policy)?
                } else {
                    session_access::allowed(c, &session)?
                };
                if !authorized {
                    return Err(AppError::Forbidden.into());
                }
                if let Some((execution, source)) = origin {
                    let exact: bool = c
                        .query_row(
                            "SELECT execution_id IS ?2 FROM sessions WHERE id=?1",
                            rusqlite::params![session.id.to_string(), execution.0.to_string()],
                            |r| r.get(0),
                        )
                        .map_err(db)?;
                    if !exact {
                        return Err(AppError::Forbidden.into());
                    }
                    session::require_consumed_source(c, scope, source)?;
                }
                let task = BackgroundTask {
                    id: Uuid::new_v4(),
                    session: session.id,
                    root: session.root_id,
                };
                owner.publication.start_task(task.id, title)?;
                Ok(task)
            },
        )
        .await
    }

    pub(crate) async fn finish_background(
        &self,
        task: BackgroundTask,
        phase: TaskPhase,
    ) -> Result<()> {
        self.writer_call(move |_, registry| {
            let owner = registry
                .sessions()?
                .active
                .get_mut(&task.session)
                .ok_or(AppError::NotFound)?;
            owner.publication.finish_task(task.id, phase)?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
