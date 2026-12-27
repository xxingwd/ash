use super::{db, get_session, session_access, Result, Store};
use crate::{
    plugin::{Snapshot, Storage},
    session_publication::{BranchScope, ExecutionId},
};
use ash_core::{AppError, AshError, SessionId};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Clone, Copy)]
struct Namespace {
    name: &'static str,
    session: Option<SessionId>,
    shared: bool,
}

type Version = Option<(i64, i64)>;

impl Namespace {
    fn version(self, c: &Connection) -> Result<Version> {
        c.query_row(
            "SELECT id,revision FROM plugin_scopes WHERE plugin=?1 AND session_id IS ?2 AND shared=?3",
            params![self.name, self.session.map(|id| id.to_string()), self.shared],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(db)
    }

    fn snapshot(self, c: &Connection) -> Result<Snapshot> {
        let version = self.version(c)?;
        let records = if let Some((id, _)) = version {
            let mut stmt = c
                .prepare("SELECT key,body FROM plugin_state WHERE scope=?1")
                .map_err(db)?;
            let rows = stmt
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db)?
        } else {
            Default::default()
        };
        Ok(Snapshot { version, records })
    }
}

impl Storage {
    fn namespace(&self, c: &Connection) -> Result<Namespace> {
        let mut ns = Namespace {
            name: self.name,
            session: None,
            shared: false,
        };
        if let Some(access) = &self.access {
            if access.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            let caller = access.scope.session_id;
            let live: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND execution_id=?2
                   AND NOT archived AND dispatch_state <> 'paused')",
                    params![caller.to_string(), access.turn.to_string()],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if !live {
                return Err(AppError::Forbidden.into());
            }
            ns.session = Some(if access.shared { access.root } else { caller });
            ns.shared = access.shared;
        }
        Ok(ns)
    }

    pub async fn is_member(&self, id: SessionId) -> Result<bool> {
        let storage = self.clone();
        self.store
            .read(move |c| {
                storage.namespace(c)?;
                let root = storage.access.ok_or(AppError::Forbidden)?.root;
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND root_id=?2 AND NOT archived)",
                    params![id.to_string(), root.to_string()],
                    |r| r.get(0),
                ).map_err(db)
            })
            .await
    }

    pub async fn snapshot(&self) -> Result<Snapshot> {
        let storage = self.clone();
        self.store
            .read(move |c| storage.namespace(c)?.snapshot(c))
            .await
    }

    pub async fn get<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        key: &str,
    ) -> Result<Option<T>> {
        let storage = self.clone();
        let key = key.to_owned();
        self.store
            .read(move |c| {
                let Some((id, _)) = storage.namespace(c)?.version(c)? else {
                    return Ok(None);
                };
                c.query_row(
                    "SELECT body FROM plugin_state WHERE scope=?1 AND key=?2",
                    params![id, key],
                    |r| super::decode(r.get(0)?),
                )
                .optional()
                .map_err(db)
            })
            .await
    }

    pub async fn put(&self, key: &str, value: &impl serde::Serialize) -> Result<()> {
        self.write(key, Some(super::encode(value)?), None).await
    }

    /// Check the whole namespace, so invariants involving multiple records remain valid.
    pub async fn put_if_unchanged(
        &self,
        snapshot: &Snapshot,
        key: &str,
        value: &impl serde::Serialize,
    ) -> Result<()> {
        self.write(key, Some(super::encode(value)?), Some(snapshot.version))
            .await
    }

    pub async fn remove(&self, key: &str) -> Result<()> {
        self.write(key, None, None).await
    }

    async fn write(
        &self,
        key: &str,
        body: Option<String>,
        expected: Option<Version>,
    ) -> Result<()> {
        if key.is_empty() {
            return Err(AshError::Config("empty plugin key".into()));
        }
        if body.as_ref().is_some_and(|s| s.len() > 1024 * 1024) {
            return Err(AppError::PayloadTooLarge.into());
        }
        let storage = self.clone();
        let key = key.to_owned();
        self.store
            .call(move |c| {
                let flags = storage.store.control.read();
                if storage
                    .access
                    .as_ref()
                    .is_some_and(|a| flags.is_stopping_scope(a.scope.session_id, a.root))
                {
                    return Err(AppError::Forbidden.into());
                }
                let tx = c.transaction().map_err(db)?;
                let ns = storage.namespace(&tx)?;
                if let Some(version) = expected {
                    if ns.version(&tx)? != version {
                        return Err(AppError::Conflict.into());
                    }
                }
                let id: i64 = tx.query_row(
                    "INSERT INTO plugin_scopes(plugin,session_id,shared,revision) VALUES(?1,?2,?3,1)
                     ON CONFLICT DO UPDATE SET revision=revision+1 RETURNING id",
                    params![ns.name, ns.session.map(|id| id.to_string()), ns.shared],
                    |r| r.get(0),
                ).map_err(db)?;
                if let Some(body) = body {
                    tx.execute(
                        "INSERT INTO plugin_state(scope,key,body) VALUES(?1,?2,?3)
                         ON CONFLICT(scope,key) DO UPDATE SET body=excluded.body",
                        params![id, key, body],
                    )
                    .map_err(db)?;
                } else if tx
                    .execute(
                        "DELETE FROM plugin_state WHERE scope=?1 AND key=?2",
                        params![id, key],
                    )
                    .map_err(db)?
                    == 0
                {
                    return Err(AppError::NotFound.into());
                }
                tx.commit().map_err(db)
            })
            .await
    }
}

fn namespaces(name: &'static str, session: SessionId, root: SessionId) -> [Namespace; 2] {
    [
        Namespace {
            name,
            session: Some(session),
            shared: false,
        },
        Namespace {
            name,
            session: Some(root),
            shared: true,
        },
    ]
}

/// Written with execution settlement. Queue mutation consumes the marker in
/// the same commit as the continuation. A no-op decision explicitly clears it.
pub(crate) struct PendingIdle {
    pub scope: BranchScope,
    pub execution: ExecutionId,
    pub reason: crate::plugin::IdleReason,
    pub attempt: u8,
}

impl PendingIdle {
    pub(super) fn save(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        tx.execute(
            "INSERT INTO plugin_idle(session_id,execution_id,reason,attempt)
             VALUES (?1,?2,?3,?4)",
            params![
                self.scope.session_id.to_string(),
                self.execution.0.to_string(),
                super::encode(&self.reason)?,
                self.attempt
            ],
        )
        .map_err(db)?;
        Ok(())
    }

    pub(super) fn load(tx: &rusqlite::Transaction<'_>) -> Result<Vec<Self>> {
        super::query(
            tx,
            "SELECT p.session_id,s.selected_branch_id,p.execution_id,p.reason,p.attempt
            FROM plugin_idle p JOIN sessions s ON p.session_id=s.id ORDER BY p.session_id",
            [],
            |row| {
                Ok(Self {
                    scope: BranchScope {
                        session_id: super::id(row, 0)?,
                        branch_id: super::id(row, 1)?,
                    },
                    execution: ExecutionId(super::id(row, 2)?),
                    reason: super::decode(row.get(3)?)?,
                    attempt: row.get(4)?,
                })
            },
        )
    }
}

/// Host-only admission facts retained while the plugin owns its snapshot.
pub(crate) struct IdleGuard {
    scope: BranchScope,
    name: &'static str,
    versions: [Version; 2],
    pub(super) next_position: u64,
    pub(super) queue_version: u64,
    pub(super) attempt: u8,
}

impl Store {
    pub(crate) async fn complete_idle(&self, execution: ExecutionId) -> Result<()> {
        self.call(move |c| {
            c.execute(
                "DELETE FROM plugin_idle WHERE execution_id=?1",
                [execution.0.to_string()],
            )
            .map_err(db)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn idle_snapshots(
        &self,
        scope: BranchScope,
        execution: Option<ExecutionId>,
        names: Vec<&'static str>,
        attempt: u8,
    ) -> Result<Vec<(IdleGuard, [Snapshot; 2])>> {
        self.read(move |c| {
            let cut = c
                .query_row(
                    "SELECT s.root_id,b.next_position,b.queue_version
                 FROM branches b JOIN sessions s ON s.id=b.session_id AND s.selected_branch_id=b.id
                 WHERE s.id=?1 AND b.id=?2 AND s.execution_id IS NULL AND NOT s.archived
                 AND s.dispatch_state <> 'paused'
                 AND (?3 IS NULL OR EXISTS(SELECT 1 FROM plugin_idle WHERE session_id=s.id AND execution_id=?3))
                 AND NOT EXISTS(SELECT 1 FROM bots WHERE session_id=s.root_id)
                 AND NOT EXISTS(SELECT 1 FROM queue WHERE session_id=s.id AND branch_id=b.id
                     AND (mode <> 'inject' OR (s.dispatch_state='resume' AND queue_order<=b.resume_through)))",
                    params![
                        scope.session_id.to_string(),
                        scope.branch_id.to_string(),
                        execution.map(|id| id.0.to_string())
                    ],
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
                    let [private, shared] = namespaces(name, scope.session_id, root);
                    let state = [private.snapshot(c)?, shared.snapshot(c)?];
                    let guard = IdleGuard {
                        scope,
                        name,
                        versions: state.each_ref().map(|s| s.version),
                        next_position,
                        queue_version,
                        attempt,
                    };
                    Ok((guard, state))
                })
                .collect()
        })
        .await
    }

    pub(crate) async fn enqueue_plugin(&self, guard: IdleGuard, text: String) -> Result<()> {
        let scope = guard.scope;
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
                || {
                    let [private, shared] =
                        namespaces(guard.name, scope.session_id, session.root_id);
                    [private.version(c)?, shared.version(c)?] != guard.versions
                }
            {
                return Ok(());
            }
            let owner = owners.load(c, scope)?;
            if owner.continue_if_idle(c, guard, text)? {
                changes.ready.notify_one();
            }
            Ok(())
        })
        .await
    }
}
