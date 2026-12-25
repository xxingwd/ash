use super::{db, get_session, session_access, Result, Store};
use crate::{
    plugin::{IdleContext, IdleReason, Snapshot, Storage},
    session_publication::BranchScope,
};
use ash_core::{AppError, AshError, BranchId, SessionId, ToolContext};
use rusqlite::{params, Connection, OptionalExtension};

fn caller(c: &Connection, ctx: &ToolContext) -> Result<(SessionId, BranchId)> {
    if ctx.cancellation.is_cancelled() {
        return Err(AshError::Cancelled);
    }
    c.query_row(
        "SELECT root_id,selected_branch_id FROM sessions WHERE id=?1 AND execution_id=?2
         AND NOT archived AND dispatch_state <> 'paused'",
        params![ctx.session_id.to_string(), ctx.turn_id.to_string()],
        |r| {
            Ok((
                super::id(r, "root_id")?,
                super::id(r, "selected_branch_id")?,
            ))
        },
    )
    .optional()
    .map_err(db)?
    .ok_or(AppError::Forbidden.into())
}

fn snapshot(
    c: &Connection,
    (root, branch_id): (SessionId, BranchId),
    name: &str,
) -> Result<Snapshot> {
    let row = c
        .query_row(
            "SELECT revision,body FROM plugin_state WHERE root_id=?1 AND plugin=?2",
            params![root.to_string(), name],
            |r| Ok((super::natural(r, 0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(db)?;
    let (revision, body) = match row {
        Some((rev, body)) => (rev, Some(body)),
        None => (0, None),
    };
    Ok(Snapshot {
        root,
        branch_id,
        revision,
        body,
    })
}

impl Storage {
    pub async fn is_member(&self, ctx: &ToolContext, id: SessionId) -> Result<bool> {
        let ctx = ctx.clone();
        self.store
            .read(move |c| {
                let (root, _) = caller(c, &ctx)?;
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions
                     WHERE id=?1 AND root_id=?2 AND NOT archived)",
                    params![id.to_string(), root.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)
            })
            .await
    }

    pub async fn load(&self, ctx: &ToolContext) -> Result<Snapshot> {
        let ctx = ctx.clone();
        let name = self.name;
        self.store
            .read(move |c| snapshot(c, caller(c, &ctx)?, name))
            .await
    }

    /// Commit only against the observed revision and a still-live invocation.
    pub async fn save(
        &self,
        ctx: &ToolContext,
        previous: &Snapshot,
        value: &impl serde::Serialize,
    ) -> Result<()> {
        let body = super::encode(value)?;
        if body.len() > 1024 * 1024 {
            return Err(AppError::PayloadTooLarge.into());
        }
        let ctx = ctx.clone();
        let name = self.name;
        let root = previous.root;
        let branch = previous.branch_id;
        let revision = super::integer(previous.revision)?;
        let control = self.store.control.clone();
        self.store
            .call(move |c| {
                let flags = control.read();
                if flags.is_stopping_scope(ctx.session_id, root)
                    || (root, branch) != caller(c, &ctx)?
                {
                    return Err(AppError::Forbidden.into());
                }
                let changed = if revision == 0 {
                    c.execute(
                        "INSERT INTO plugin_state(root_id,plugin,revision,body)
                         VALUES(?1,?2,1,?3) ON CONFLICT DO NOTHING",
                        params![root.to_string(), name, body],
                    )
                } else {
                    c.execute(
                        "UPDATE plugin_state SET revision=revision+1,body=?3
                         WHERE root_id=?1 AND plugin=?2 AND revision=?4",
                        params![root.to_string(), name, body, revision],
                    )
                }
                .map_err(db)?;
                if changed == 0 {
                    return Err(AppError::Conflict.into());
                }
                Ok(())
            })
            .await
    }
}

impl Store {
    pub(crate) async fn idle_snapshots(
        &self,
        scope: BranchScope,
        names: Vec<&'static str>,
        reason: IdleReason,
        attempt: u8,
    ) -> Result<Vec<IdleContext>> {
        self.read(move |c| {
            let cut = c
                .query_row(
                    "SELECT s.root_id,b.next_position,b.queue_version
                 FROM branches b JOIN sessions s ON s.id=b.session_id AND s.selected_branch_id=b.id
                 WHERE s.id=?1 AND b.id=?2 AND s.execution_id IS NULL AND NOT s.archived
                 AND s.dispatch_state <> 'paused'
                 AND NOT EXISTS(SELECT 1 FROM bots WHERE session_id=s.root_id)
                 AND NOT EXISTS(SELECT 1 FROM queue WHERE session_id=s.id AND branch_id=b.id
                     AND (mode <> 'inject' OR (s.dispatch_state='resume' AND queue_order<=b.resume_through)))",
                    params![scope.session_id.to_string(), scope.branch_id.to_string()],
                    |r| {
                        Ok((
                            super::id(r, "root_id")?,
                            super::natural(r, 1)?,
                            super::natural(r, 2)?,
                        ))
                    },
                )
                .optional()
                .map_err(db)?;
            let Some((root, next_position, queue_version)) = cut else {
                return Ok(vec![]);
            };
            names
                .into_iter()
                .map(|name| {
                    Ok(IdleContext {
                        session_id: scope.session_id,
                        reason,
                        attempt,
                        state: snapshot(c, (root, scope.branch_id), name)?,
                        next_position,
                        queue_version,
                    })
                })
                .collect()
        })
        .await
    }

    pub(crate) async fn enqueue_plugin(
        &self,
        scope: BranchScope,
        name: &'static str,
        ctx: IdleContext,
        text: String,
    ) -> Result<()> {
        let control = self.control.clone();
        let changes = self.input_changes.clone();
        self.writer_call(move |c, registry| {
            let flags = control.read();
            let session = get_session(c, scope.session_id)?;
            let owners = registry.sessions()?;
            let route = owners
                .route
                .as_deref()
                .ok_or(AppError::StorageUnavailable)?;
            if flags.is_stopping(&session)
                || session_access::scope(&session) != scope
                || !session_access::eligible(c, &session, route)?
                || c.query_row(
                    "SELECT coalesce((SELECT revision FROM plugin_state WHERE root_id=?1 AND plugin=?2),0)",
                    params![session.root_id.to_string(), name],
                    |r| super::natural(r, 0),
                ).map_err(db)? != ctx.state.revision
            {
                return Ok(());
            }
            let owner = owners.load(c, scope)?;
            if owner.continue_if_idle(c, ctx, text)? {
                changes.ready.notify_one();
            }
            Ok(())
        })
        .await
    }
}
