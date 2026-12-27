//! Read the directory on subscription and stage targeted changes on the writer.
use super::session_access::{MANAGED, ORDINARY, ROOT_JOINS};
use super::{
    bot_management, bots, commit_staged, db, get_project, get_session, id, project, query,
    session_access, session_controls, session_retirement, set_session_archived_in, LiveControl,
    Result,
};
use crate::{
    session::summary,
    session_publication::{
        CatalogEvent, CatalogSnapshot, MessageText, OpeningCatalog, SessionSummary, Watch, WatchId,
    },
    Project, Session, SessionArchiveTarget,
};
use ash_core::{AppError, AshError, ModelId, ProjectId, SessionId};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::{collections::HashMap, path::Path, sync::Arc};

const ARCHIVE_SCAN_LIMIT: usize = 64;

pub struct ArchivedSession {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub title: Option<String>,
    pub name: String,
    pub revision: u64,
}

pub struct ArchivePage {
    pub sessions: Vec<ArchivedSession>,
    pub next: Option<i64>,
}

const ARCHIVED_ROOT: &str = "r.archived AND r.parent_id IS NULL AND r.root_id=r.id
    AND NOT p.archived AND w.project_id=p.id";

fn has_project_archives(c: &Connection, project: ProjectId) -> Result<bool> {
    c.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM sessions r {ROOT_JOINS}
            WHERE r.project_id=?1 AND {ARCHIVED_ROOT} AND {ORDINARY} AND {MANAGED})"
        ),
        [project.to_string()],
        |r| r.get(0),
    )
    .map_err(db)
}

fn archived_page(c: &Connection, after: i64) -> Result<ArchivePage> {
    // Limit scanned rows, including hidden and unarchived ones. Only the numeric
    // scan position crosses the page boundary, never a hidden session ID.
    let title = super::session_title!("r");
    let mut stmt = c
        .prepare_cached(&format!(
            "SELECT r.rowid, r.id, r.project_id, {title} AS title, r.name, r.revision,
            CASE WHEN {ARCHIVED_ROOT} AND {ORDINARY} THEN {MANAGED} ELSE 0 END AS visible
         FROM sessions r {ROOT_JOINS}
         WHERE r.rowid > ?1 ORDER BY r.rowid LIMIT ?2"
        ))
        .map_err(db)?;
    let mut rows = stmt
        .query(params![after, ARCHIVE_SCAN_LIMIT as i64 + 1])
        .map_err(db)?;
    let mut sessions = Vec::new();
    let mut cursor = after;
    for _ in 0..ARCHIVE_SCAN_LIMIT {
        let Some(row) = rows.next().map_err(db)? else {
            return Ok(ArchivePage {
                sessions,
                next: None,
            });
        };
        cursor = row.get(0).map_err(db)?;
        if row.get("visible").map_err(db)? {
            sessions.push(ArchivedSession {
                id: id(row, "id").map_err(db)?,
                project_id: id(row, "project_id").map_err(db)?,
                title: row
                    .get::<_, Option<String>>("title")
                    .map_err(db)?
                    .map(|title| title.chars().take(256).collect()),
                name: row
                    .get::<_, String>("name")
                    .map_err(db)?
                    .chars()
                    .take(256)
                    .collect(),
                revision: super::natural(row, "revision").map_err(db)?,
            });
        }
    }
    let next = rows.next().map_err(db)?.is_some().then_some(cursor);
    Ok(ArchivePage { sessions, next })
}

fn projects(c: &Connection) -> Result<Vec<Project>> {
    query(c,"SELECT * FROM projects WHERE NOT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=projects.id) ORDER BY sort_order, id",[],project)
}

#[derive(Default)]
struct Rows {
    sessions: Vec<Arc<SessionSummary>>,
    bots: Vec<Arc<SessionSummary>>,
}

enum Range {
    All,
    Root(SessionId),
    Project(ProjectId),
}

fn rows<'a>(
    c: &Connection,
    latest: impl Fn(SessionId) -> Option<&'a MessageText>,
    flags: &LiveControl,
    range: Range,
) -> Result<Rows> {
    use super::{session::summary::FIELDS, SESSION_FIELDS};
    let (filter, value) = match range {
        Range::All => ("1", None),
        Range::Root(id) => ("s.root_id=?1", Some(id.to_string())),
        Range::Project(id) => ("s.project_id=?1", Some(id.to_string())),
    };
    // A Web bot has a separate directory entry and never exposes children here.
    #[cfg(test)]
    let started = std::time::Instant::now();
    let mut stmt=c.prepare_cached(&format!("SELECT {SESSION_FIELDS}, {FIELDS},
        bot.session_id IS NOT NULL AS is_bot
        FROM sessions s
        JOIN branches b ON b.session_id=s.id AND b.id=s.selected_branch_id
        JOIN sessions r ON r.id=s.root_id AND r.project_id=s.project_id
        {ROOT_JOINS}
        WHERE {filter} AND NOT s.archived AND NOT r.archived AND r.parent_id IS NULL AND r.root_id=r.id
          AND ((s.id=r.id AND bw.bot_id=r.id AND bot.session_id=r.id)
            OR ({ORDINARY} AND NOT p.archived AND w.project_id=p.id AND {MANAGED}
                AND (s.id=r.id OR NOT EXISTS(SELECT 1 FROM bots WHERE session_id=s.id))))")).map_err(db)?;
    let mut query = stmt.query(rusqlite::params_from_iter(value)).map_err(db)?;
    let mut rows = Rows::default();
    #[cfg(test)]
    let mut assembly = std::time::Duration::ZERO;
    while let Some(row) = query.next().map_err(db)? {
        #[cfg(test)]
        let row_started = std::time::Instant::now();
        let Some(summary) = summary::member(row, &latest, flags)? else {
            continue;
        };
        if row.get::<_, bool>("is_bot").map_err(db)? {
            rows.bots.push(summary);
        } else {
            rows.sessions.push(summary);
        }
        #[cfg(test)]
        {
            assembly += row_started.elapsed();
        }
    }
    // Ordering by random UUIDs in SQLite forces scattered table reads. Sort
    // the collected references instead, keeping the same order for each list.
    #[cfg(test)]
    let sort_started = std::time::Instant::now();
    for list in [&mut rows.sessions, &mut rows.bots] {
        list.sort_unstable_by_key(|row| row.session.id);
    }
    #[cfg(test)]
    if rows.sessions.len() >= 10_000 {
        assembly += sort_started.elapsed();
        eprintln!(
            "catalog SQL {:?}, assembly {:?}",
            started.elapsed() - assembly,
            assembly
        );
    }
    Ok(rows)
}

pub(super) type Reply = tokio::sync::oneshot::Sender<Result<OpeningCatalog>>;
type Subscriber = (Reply, Watch<CatalogEvent>);

pub(super) fn open(
    c: &Connection,
    writer: &mut super::writer::Writer,
    store: &super::Store,
    runtime: tokio::runtime::Handle,
    replies: Vec<Reply>,
) {
    let flags = store.control.read();
    if flags.shutdown {
        return unavailable(replies);
    }
    let Ok((owners, catalog)) = writer.sessions_and_catalog() else {
        return unavailable(replies);
    };
    let observed = catalog.observed();
    let mut waiting = Vec::new();
    for reply in replies.into_iter().filter(|reply| !reply.is_closed()) {
        match catalog.subscribe() {
            Ok(mut stream) => {
                store.release_on_drop(&mut stream);
                waiting.push((reply, stream));
            }
            Err(error) => {
                let _ = reply.send(Err(error.into()));
            }
        }
    }
    let Some((_, first)) = waiting.first() else {
        return;
    };
    let watch_id = first.id();

    // The first observer seeds routing before the writer accepts any changes.
    if !observed || !store.database.is_file() {
        let result = projects(c).and_then(|projects| {
            snapshot(
                c,
                projects,
                summary::messages(&owners.active),
                &flags,
                watch_id,
            )
        });
        if let Ok(snapshot) = &result {
            catalog.seed(snapshot);
        }
        deliver(waiting, result);
        return;
    }

    // BEGIN is deferred. Reading projects pins the WAL snapshot before the
    // writer can publish any later commits to the new mailboxes.
    let reader = match store.database.reader() {
        Ok(reader) => reader,
        Err(error) => return deliver(waiting, Err(error)),
    };
    let projects = match projects(&reader.connection) {
        Ok(projects) => projects,
        Err(error) => return deliver(waiting, Err(error)),
    };
    let live: HashMap<_, _> = owners
        .active
        .iter()
        .filter_map(|(&id, owner)| Some((id, owner.publication.latest_message()?.clone())))
        .collect();
    let stopping = LiveControl {
        scopes: flags.scopes.clone(),
        ..Default::default()
    };
    let shutdown = store.shutdown.clone();
    runtime.spawn_blocking(move || {
        if waiting.iter().all(|(reply, _)| reply.is_closed()) {
            return;
        }
        let result = snapshot(
            &reader.connection,
            projects,
            |id| live.get(&id),
            &stopping,
            watch_id,
        );
        drop(reader);
        if shutdown.is_cancelled() {
            return unavailable(waiting.into_iter().map(|(reply, _)| reply));
        }
        deliver(waiting, result);
    });
}

fn snapshot<'a>(
    c: &Connection,
    projects: Vec<Project>,
    latest: impl Fn(SessionId) -> Option<&'a MessageText>,
    flags: &LiveControl,
    watch_id: WatchId,
) -> Result<CatalogSnapshot> {
    let rows = rows(c, latest, flags, Range::All)?;
    CatalogSnapshot::new(watch_id, projects, rows.sessions, rows.bots).map_err(Into::into)
}

fn unavailable(replies: impl IntoIterator<Item = Reply>) {
    for reply in replies {
        let _ = reply.send(Err(AppError::StorageUnavailable.into()));
    }
}

fn deliver(waiting: Vec<Subscriber>, result: Result<CatalogSnapshot>) {
    let result = result.map_err(Arc::new);
    for (reply, stream) in waiting {
        let opening = match &result {
            Ok(snapshot) => OpeningCatalog::new(snapshot, stream).map_err(Into::into),
            Err(error) => Err(match error.as_ref() {
                AshError::App(e) => (*e).into(),
                _ => db(error.clone()),
            }),
        };
        let _ = reply.send(opening);
    }
}

pub(super) fn register(
    tx: &Transaction<'_>,
    directory: &Path,
    name: Option<String>,
) -> Result<Project> {
    let owned: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM projects p JOIN bot_workspaces w ON w.project_id=p.id WHERE p.directory=?1)", [directory.to_string_lossy()], |r| r.get(0)).map_err(db)?;
    if owned {
        return Err(AppError::Forbidden.into());
    }
    tx.execute("INSERT INTO projects(id,directory,name,sort_order) VALUES(?1,?2,?3,(SELECT coalesce(max(sort_order),-1)+1 FROM projects)) ON CONFLICT(directory) DO UPDATE SET archived=0,name=coalesce(excluded.name,projects.name)", params![ProjectId::new().to_string(), directory.to_string_lossy(), name]).map_err(db)?;
    tx.query_row(
        "SELECT * FROM projects WHERE directory=?1",
        [directory.to_string_lossy()],
        project,
    )
    .map_err(db)
}

pub(super) fn update(
    tx: &Transaction<'_>,
    id: ProjectId,
    name: Option<String>,
    archived: bool,
) -> Result<Project> {
    if bot_management::owns_project(tx, id)? {
        return Err(AppError::Forbidden.into());
    }
    if archived {
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE project_id=?1 AND execution_id IS NOT NULL)
             OR EXISTS(SELECT 1 FROM session_workspaces w JOIN sessions s ON s.id=w.session_id
                       WHERE w.project_id=?1 AND s.execution_id IS NOT NULL)",
            [id.to_string()],
            |row| row.get(0),
        ).map_err(db)?;
        if active {
            return Err(AppError::Busy.into());
        }
    }
    let changed = tx
        .execute(
            "UPDATE projects SET name=?2,archived=?3 WHERE id=?1",
            params![id.to_string(), name, archived],
        )
        .map_err(db)?;
    if changed == 0 {
        return Err(AppError::NotFound.into());
    }
    if archived {
        tx.execute("UPDATE sessions SET dispatch_state='idle' WHERE project_id=?1 AND dispatch_state IN ('queued','resume')", [id.to_string()]).map_err(db)?;
    }
    get_project(tx, id)
}

pub(super) fn reorder(
    tx: &Transaction<'_>,
    source: ProjectId,
    before: Option<ProjectId>,
) -> Result<()> {
    if bot_management::owns_project(tx, source)?
        || before
            .map(|id| bot_management::owns_project(tx, id))
            .transpose()?
            .unwrap_or(false)
    {
        return Err(AppError::Forbidden.into());
    }
    if get_project(tx, source)?.archived {
        return Err(AppError::Conflict.into());
    }
    if let Some(anchor) = before {
        if get_project(tx, anchor)?.archived {
            return Err(AppError::Conflict.into());
        }
        if source == anchor {
            return Ok(());
        }
    }
    let mut projects: Vec<ProjectId> = query(
        tx,
        "SELECT id FROM projects WHERE id!=?1 AND NOT EXISTS(SELECT 1 FROM bot_workspaces WHERE project_id=projects.id) ORDER BY sort_order, id",
        [source.to_string()],
        |r| id(r, "id"),
    )?;
    let position = match before {
        Some(anchor) => projects
            .iter()
            .position(|id| *id == anchor)
            .ok_or(AppError::NotFound)?,
        None => projects.len(),
    };
    projects.insert(position, source);
    for (position, id) in projects.iter().enumerate() {
        tx.execute(
            "UPDATE projects SET sort_order=?2 WHERE id=?1",
            params![id.to_string(), position as i64],
        )
        .map_err(db)?;
    }
    Ok(())
}

fn stage_archive(
    tx: &Transaction<'_>,
    flags: &LiveControl,
    has_running_tasks: &dyn Fn(SessionId) -> bool,
    session: Session,
    archived: bool,
    expected: u64,
) -> Result<Option<(SessionId, bool)>> {
    if flags.is_stopping(&session) {
        return Err(AppError::Busy.into());
    }
    if session.revision != expected {
        return Err(AppError::Conflict.into());
    }
    let id = session.id;
    if !session_access::ordinary_root(tx, &session)? {
        return Err(AppError::Forbidden.into());
    }
    if session.archived == archived {
        return Ok(None);
    }
    if archived
        && session_controls::members(tx, id)?
            .into_iter()
            .any(|(member, active)| {
                active || flags.is_stopping_scope(member, id) || has_running_tasks(member)
            })
    {
        return Err(AppError::Busy.into());
    }
    let queued = archived
        && tx
            .query_row(
                "SELECT dispatch_state IN ('queued','resume') FROM sessions WHERE id=?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .map_err(db)?;
    set_session_archived_in(tx, id, archived, expected)?;
    Ok(Some((id, queued)))
}

pub(crate) enum ModelChange {
    Main(ModelId),
    Child(Option<String>),
}

pub(super) fn require_idle(c: &Connection, id: SessionId) -> Result<()> {
    // Passive child reports wait for the next input. They have no model request of their own.
    let busy: bool = c
        .query_row(
            "SELECT s.execution_id IS NOT NULL OR EXISTS(
                SELECT 1 FROM queue q JOIN items i ON i.id=q.item_id
                WHERE q.session_id=s.id AND (q.mode<>'inject'
                    OR json_extract(i.preview,'$.source') IS NOT 'agent_finished')
             ) FROM sessions s WHERE s.id=?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .map_err(db)?;
    if busy {
        return Err(AppError::Busy.into());
    }
    Ok(())
}

/// The caller owns the revision bump and publishes the combined change.
pub(super) fn write_main_model(
    tx: &Transaction<'_>,
    session: &Session,
    model: ModelId,
) -> Result<()> {
    if session.config.model == model {
        return Ok(());
    }
    let mut config = session.config.clone();
    config.model = model;
    tx.execute(
        "UPDATE sessions SET config=?2 WHERE id=?1",
        params![session.id.to_string(), super::encode(&config)?],
    )
    .map_err(db)?;
    // Keep public history but stop replaying the previous model's provider atoms.
    tx.execute(
        "UPDATE branches SET provider_floor=head_position WHERE session_id=?1",
        [session.id.to_string()],
    )
    .map_err(db)?;
    Ok(())
}

#[derive(Default)]
struct Changes {
    project_visibility: Option<(ProjectId, bool)>,
    projects_changed: bool,
    bots_changed: bool,
    metadata: Vec<(SessionId, bool)>,
    archives_invalidated: bool,
    restore: bool,
}

impl Changes {
    fn archive(metadata: Vec<(SessionId, bool)>, archived: bool) -> Self {
        Self {
            project_visibility: None,
            projects_changed: false,
            bots_changed: false,
            archives_invalidated: !metadata.is_empty(),
            restore: !archived,
            metadata,
        }
    }
}

impl super::Store {
    pub(crate) async fn open_catalog(&self) -> Result<OpeningCatalog> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.sender
            .send(super::Job::OpenCatalog {
                store: Box::new(self.clone()),
                runtime: tokio::runtime::Handle::current(),
                reply,
            })
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        result.await.map_err(|_| AppError::StorageUnavailable)?
    }

    async fn mutate_catalog<T: Send + 'static>(
        &self,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
        work: impl FnOnce(
                &Transaction<'_>,
                &super::LiveControl,
                &dyn Fn(SessionId) -> bool,
            ) -> Result<(T, Changes)>
            + Send
            + 'static,
    ) -> Result<T> {
        #[cfg(target_os = "linux")]
        let terminals = self.agent_terminals.clone();
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let _permit = permit;
            let flags = control.read();
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            let (owners, catalog) = owners.sessions_and_catalog()?;
            catalog.check_valid()?;

            let tx = c.transaction().map_err(db)?;
            #[cfg(target_os = "linux")]
            let mut external = Vec::new();
            let staged = (|| {
                let has_running_tasks = |id| {
                    owners
                        .active
                        .get(&id)
                        .is_some_and(|owner| owner.publication.has_running_tasks())
                };
                let (value, changed) = work(&tx, &flags, &has_running_tasks)?;
                let projects = changed
                    .projects_changed
                    .then(|| projects(&tx))
                    .transpose()?;
                let mut added = Vec::new();
                let mut removed = Vec::new();
                if let Some((project, archived)) = changed.project_visibility {
                    if archived {
                        #[cfg(target_os = "linux")]
                        {
                            external = query(&tx,
                                "SELECT w.session_id FROM session_workspaces w JOIN sessions s ON s.id=w.session_id
                                 WHERE w.project_id=?1 AND s.project_id<>?1",
                                [project.to_string()], |row| id(row, "session_id"))?;
                        }
                        removed = query(
                            &tx,
                            "SELECT id FROM sessions WHERE project_id=?1 ORDER BY id",
                            [project.to_string()],
                            |row| id(row, "id"),
                        )?;
                    } else {
                        added =
                            rows(&tx, summary::messages(&owners.active), &flags, Range::Project(project))?.sessions;
                    }
                } else if changed.archives_invalidated {
                    for &(root, _) in &changed.metadata {
                        if !changed.restore {
                            removed.extend(query(
                                &tx,
                                "SELECT id FROM sessions WHERE root_id=?1 ORDER BY id",
                                [root.to_string()],
                                |row| id::<SessionId>(row, "id"),
                            )?);
                        } else {
                            added.extend(
                                rows(&tx, summary::messages(&owners.active), &flags, Range::Root(root))?.sessions,
                            );
                        }
                    }
                }
                let mut plans = Vec::new();
                let mut summaries = Vec::new();
                for (id, queue_changed) in changed.metadata {
                    if let Some(owner) = owners.active.get(&id) {
                        plans.push((id, owner.stage_catalog_metadata(&tx, queue_changed)?));
                    } else if !changed.archives_invalidated && changed.project_visibility.is_none()
                    {
                        summaries.push(super::session::summary::stored(&tx, id)?);
                    }
                }
                Ok((
                    value,
                    projects,
                    added,
                    removed,
                    changed.archives_invalidated,
                    changed.bots_changed,
                    plans,
                    summaries,
                ))
            })();
            match super::commit_staged(tx, staged) {
                Ok((value, projects, added, removed, archives, bots_changed, plans, summaries)) => {
                    #[cfg(target_os = "linux")]
                    if !removed.is_empty() || !external.is_empty() {
                        terminals.cancel_owners(&removed.iter().copied().chain(external).collect());
                    }
                    if archives || !removed.is_empty() || !added.is_empty() {
                        for id in removed
                            .iter()
                            .copied()
                            .chain(added.iter().map(|s| s.session.root_id))
                            .chain(plans.iter().map(|(id, ..)| *id))
                        {
                            owners.member_roots.insert(id);
                        }
                    }
                    for (id, plan) in plans {
                        owners
                            .active
                            .get_mut(&id)
                            .ok_or(AppError::StorageUnavailable)?
                            .publication
                            .publish(plan);
                    }
                    for row in summaries {
                        owners.changes.insert(row.session.id, row);
                    }
                    catalog.visibility(projects, added, removed, archives);
                    if bots_changed {
                        catalog.bots_updated();
                    }
                    Ok(value)
                }
                Err(error) => {
                    if matches!(error, ash_core::AshError::App(AppError::OutcomeUnknown)) {
                        catalog.invalidate();
                        for owner in owners.active.values_mut() {
                            owner.publication.invalidate();
                        }
                    }
                    Err(error)
                }
            }
        })
        .await
    }

    pub(crate) async fn register_project(
        &self,
        directory: std::path::PathBuf,
        name: Option<String>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<Project> {
        self.mutate_catalog(permit, move |tx, _, _| {
            let was_removed = tx
                .query_row(
                    "SELECT archived FROM projects WHERE directory=?1",
                    [directory.to_string_lossy()],
                    |row| row.get::<_, bool>(0),
                )
                .optional()
                .map_err(db)?
                == Some(true);
            let before = projects(tx)?;
            let project = register(tx, &directory, name)?;
            let project_id = project.id;
            let projects_changed = !before.contains(&project);
            let archives_invalidated = was_removed && has_project_archives(tx, project.id)?;
            Ok((
                project,
                Changes {
                    projects_changed,
                    project_visibility: was_removed.then_some((project_id, false)),
                    archives_invalidated,
                    ..Changes::default()
                },
            ))
        })
        .await
    }

    pub(crate) async fn update_project(
        &self,
        id: ProjectId,
        name: Option<Option<String>>,
        archived: bool,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<Project> {
        self.mutate_catalog(permit, move |tx, flags, has_running_tasks| {
            let previous = get_project(tx, id)?;
            let mut changed = Changes::default();
            if archived && !previous.archived {
                changed.archives_invalidated = has_project_archives(tx, id)?;
            }
            if archived {
                let mut stmt = tx
                    .prepare(
                        "SELECT id, root_id, dispatch_state IN ('queued','resume')
                     FROM sessions WHERE project_id=?1",
                    )
                    .map_err(db)?;
                let mut rows = stmt.query([id.to_string()]).map_err(db)?;
                while let Some(row) = rows.next().map_err(db)? {
                    let session = super::id(row, 0).map_err(db)?;
                    let root = super::id(row, 1).map_err(db)?;
                    if flags.is_stopping_scope(session, root) || has_running_tasks(session) {
                        return Err(AppError::Busy.into());
                    }
                    if row.get(2).map_err(db)? {
                        changed.metadata.push((session, true));
                    }
                }
            }
            let name = name.unwrap_or_else(|| previous.name.clone());
            changed.projects_changed = previous.name != name || previous.archived != archived;
            changed.project_visibility = (previous.archived != archived).then_some((id, archived));
            let project = update(tx, id, name, archived)?;
            if previous.archived && !archived {
                changed.archives_invalidated = has_project_archives(tx, id)?;
            }
            Ok((project, changed))
        })
        .await
    }

    pub(crate) async fn reorder_project(
        &self,
        id: ProjectId,
        before: Option<ProjectId>,
    ) -> Result<()> {
        self.mutate_catalog(None, move |tx, _, _| {
            let prior = projects(tx)?;
            reorder(tx, id, before)?;
            Ok((
                (),
                Changes {
                    projects_changed: prior != projects(tx)?,
                    ..Changes::default()
                },
            ))
        })
        .await
    }

    pub(crate) async fn set_session_model(
        &self,
        id: SessionId,
        change: ModelChange,
        expected: u64,
        route: Arc<str>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        self.mutate_catalog(permit, move |tx, flags, _| {
            let session = session_access::authorize(tx, id, None, &route, &session_access::Access::Read)?;
            if session.revision != expected {
                return Err(AppError::Conflict.into());
            }
            if flags.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            require_idle(tx, id)?;
            let mut changes = Changes::default();
            match change {
                ModelChange::Main(model) => {
                    if session.config.model == model {
                        return Ok(((), changes));
                    }
                    changes.bots_changed = tx.execute(
                        "UPDATE bots SET model_override=?2 WHERE session_id=?1",
                        params![id.to_string(), model.as_str()],
                    ).map_err(db)? > 0;
                    write_main_model(tx, &session, model)?;
                }
                ModelChange::Child(model) => {
                    if session.parent_id.is_some() {
                        return Err(AppError::Forbidden.into());
                    }
                    let changed = if let Some(model) = model {
                        tx.execute(
                            "INSERT INTO session_child_models(session_id,model) VALUES(?1,?2)
                             ON CONFLICT(session_id) DO UPDATE SET model=excluded.model WHERE model<>excluded.model",
                            params![id.to_string(), model],
                        )
                    } else {
                        tx.execute("DELETE FROM session_child_models WHERE session_id=?1", [id.to_string()])
                    }.map_err(db)?;
                    if changed == 0 {
                        return Ok(((), changes));
                    }
                }
            }
            tx.execute("UPDATE sessions SET revision=revision+1 WHERE id=?1", [id.to_string()]).map_err(db)?;
            changes.metadata.push((id, false));
            Ok(((), changes))
        }).await
    }

    pub(crate) async fn archived_sessions(&self, after: i64) -> Result<ArchivePage> {
        let control = self.control.clone();
        self.writer_call(move |c, owners| {
            let flags = control.read();
            owners.sessions()?;
            if flags.shutdown {
                return Err(AppError::StorageUnavailable.into());
            }
            archived_page(c, after)
        })
        .await
    }

    pub(crate) async fn delete_session(&self, id: SessionId, expected: u64) -> Result<()> {
        #[cfg(target_os = "linux")]
        let terminals = self.agent_terminals.clone();
        let control = self.control.clone();
        let _cleanup = self
            .writer_call(move |c, owners| {
                let flags = control.read();
                if flags.shutdown {
                    return Err(AppError::StorageUnavailable.into());
                }
                let (owners, catalog) = owners.sessions_and_catalog()?;
                catalog.check_valid()?;

                let tx = c.transaction().map_err(db)?;
                let mut affected = vec![id];
                let staged = (|| {
                    let root = get_session(&tx, id)?;
                    if !session_access::ordinary_root(&tx, &root)? {
                        return Err(AppError::Forbidden.into());
                    }
                    if root.revision != expected {
                        return Err(AppError::Conflict.into());
                    }
                    let members = session_controls::members(&tx, id)?;
                    affected.extend(members.keys().copied().filter(|member| *member != id));
                    for (&member, &active) in &members {
                        if member != id && bots::bot_enabled(&tx, member)?.is_some() {
                            return Err(AppError::Forbidden.into());
                        }
                        let owner = owners.active.get(&member);
                        if let Some(owner) = owner {
                            owner.publication.check_valid()?;
                        }
                        if active
                            || flags.is_stopping_scope(member, id)
                            || owner.is_some_and(|owner| owner.publication.has_running_tasks())
                        {
                            return Err(AppError::Busy.into());
                        }
                    }
                    let archives_invalidated = root.archived;
                    session_retirement::retire_history_tree(&tx, id, &affected)?;
                    Ok(archives_invalidated)
                })();
                match commit_staged(tx, staged) {
                    Ok(archives) => {
                        catalog.visibility(None, vec![], affected.clone(), archives);
                        for id in affected {
                            if let Some(mut owner) = owners.remove(&id) {
                                owner.publication.deleted();
                            }
                        }
                        #[cfg(target_os = "linux")]
                        let cleanup = terminals.cancel_scope(id);
                        #[cfg(not(target_os = "linux"))]
                        let cleanup = ();
                        Ok(cleanup)
                    }
                    Err(error) => {
                        if matches!(error, AshError::App(AppError::OutcomeUnknown)) {
                            for id in affected {
                                if let Some(owner) = owners.active.get_mut(&id) {
                                    owner.publication.invalidate();
                                }
                            }
                            catalog.invalidate();
                        }
                        Err(error)
                    }
                }
            })
            .await?;
        #[cfg(target_os = "linux")]
        if !crate::agent_terminal::wait_cleanup(_cleanup).await {
            tracing::warn!(%id,"private terminal cleanup is still in progress after deletion");
        }
        Ok(())
    }

    pub(crate) async fn rename_session(
        &self,
        id: SessionId,
        title: String,
        expected: u64,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        self.mutate_catalog(permit, move |tx, flags, _| {
            let session = get_session(tx, id)?;
            if !session_access::allowed(tx, &session)? {
                return Err(AppError::Forbidden.into());
            }
            if flags.is_stopping(&session) {
                return Err(AppError::Busy.into());
            }
            if session.revision != expected {
                return Err(AppError::Conflict.into());
            }
            if session.title.as_deref() == Some(title.as_str()) {
                return Ok(((), Changes::default()));
            }
            tx.execute(
                "UPDATE sessions SET title=?2,revision=revision+1 WHERE id=?1",
                params![id.to_string(), title],
            )
            .map_err(db)?;
            Ok((
                (),
                Changes {
                    metadata: vec![(id, false)],
                    ..Changes::default()
                },
            ))
        })
        .await
    }

    pub(crate) async fn archive_session(
        &self,
        id: SessionId,
        archived: bool,
        expected: u64,
    ) -> Result<()> {
        self.mutate_catalog(None, move |tx, flags, has_running_tasks| {
            let session = get_session(tx, id)?;
            let changed = stage_archive(tx, flags, has_running_tasks, session, archived, expected)?;
            Ok((
                (),
                Changes::archive(changed.into_iter().collect(), archived),
            ))
        })
        .await
    }

    pub(crate) async fn archive_sessions(
        &self,
        project: ProjectId,
        targets: Vec<SessionArchiveTarget>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<()> {
        self.mutate_catalog(permit, move |tx, flags, has_running_tasks| {
            let mut changed = Vec::with_capacity(targets.len());
            for target in targets {
                let session = get_session(tx, target.session_id)?;
                if session.project_id != project {
                    return Err(AppError::Forbidden.into());
                }
                if session.archived {
                    return Err(AppError::Conflict.into());
                }
                let plan = stage_archive(
                    tx,
                    flags,
                    has_running_tasks,
                    session,
                    true,
                    target.expected_revision,
                )?;
                changed.extend(plan);
            }
            Ok(((), Changes::archive(changed, true)))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_publication::{CatalogEvent, Delivery, Event};
    use ash_core::{ModelClient, ModelRequest, ModelStream, ProtocolError};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    struct Never;
    impl ModelClient for Never {
        fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            panic!("the catalog test never starts a model")
        }
    }

    #[tokio::test]
    async fn start_publishes_the_first_input_title_and_preserves_renames() {
        use ash_core::{Input, InputMode, ItemId, ModelEvent, StopReason};

        struct Done;
        impl ModelClient for Done {
            fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
                Ok(Box::pin(futures::stream::iter([Ok(ModelEvent::Stop(
                    StopReason::EndTurn,
                ))])))
            }
        }
        let (app, project) = crate::App::session_fixture(Arc::new(Done)).await.unwrap();
        let mut catalog = app.open_catalog().await.unwrap().start_after_snapshot();
        let id = SessionId::new();
        let title = "会".repeat(100);
        let branch = app
            .start_session(
                id,
                project,
                "fixture/text".into(),
                ItemId::new(),
                Input::user(format!("  {title}多余  ")),
            )
            .await
            .unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("missing first catalog publication");
        };
        assert!(batch.events.iter().any(|event| matches!(event,
            CatalogEvent::SessionsUpdated { sessions, .. }
            if sessions.iter().any(|row| row.session.id == id && row.session.title.as_ref() == Some(&title)))));
        app.drain(id).await.unwrap();
        // A start receipt also identifies the first text when no title was stored.
        app.store
            .call(move |db| {
                db.execute(
                    "UPDATE sessions SET title=NULL WHERE id=?1",
                    [id.to_string()],
                )
                .unwrap();
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            app.open_catalog().await.unwrap().snapshot().sessions[0]
                .session
                .title
                .as_ref(),
            Some(&title)
        );
        app.send(branch, ItemId::new(), "追问".into(), InputMode::Followup)
            .await
            .unwrap();
        app.drain(id).await.unwrap();
        let row = app.read_session(id).await.unwrap();
        assert_eq!(row.session.title.as_ref(), Some(&title));
        app.rename_session(id, "自定义".into(), row.session.revision)
            .await
            .unwrap();
        app.send(branch, ItemId::new(), "下一条".into(), InputMode::Followup)
            .await
            .unwrap();
        app.drain(id).await.unwrap();
        assert_eq!(
            app.read_session(id).await.unwrap().session.title.as_deref(),
            Some("自定义")
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn rename_publishes_title_and_revision_to_both_existing_watches() {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let scope = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let mut detail = text
            .watch_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        text.rename_session(scope.session_id, "  新标题  ".into(), 0)
            .await
            .unwrap();
        assert!(matches!(
            text.rename_session(scope.session_id, "过期".into(), 0)
                .await,
            Err(AshError::App(AppError::Conflict))
        ));
        let matches = |row: &SessionSummary| {
            row.session.id == scope.session_id
                && row.session.revision == 1
                && row.session.title.as_deref() == Some("新标题")
        };
        let Some(Delivery::Batch(batch)) =
            tokio::time::timeout(Duration::from_secs(3), detail.recv())
                .await
                .unwrap()
        else {
            panic!("missing detail publication")
        };
        assert!(batch
            .events
            .iter()
            .any(|e| matches!(e, Event::SessionUpdated(row) if matches(row))));
        let Some(Delivery::Batch(batch)) =
            tokio::time::timeout(Duration::from_secs(3), catalog.recv())
                .await
                .unwrap()
        else {
            panic!("missing catalog publication")
        };
        assert!(batch.events.iter().any(
            |e| matches!(e, CatalogEvent::SessionsUpdated { sessions, .. }
            if sessions.iter().any(|row| matches(row)))
        ));
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn archive_batch_rejects_all_if_any_revision_has_changed() {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let first = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap()
            .session_id;
        let second = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap()
            .session_id;
        let untouched = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap()
            .session_id;
        let batch = |revision| {
            vec![
                SessionArchiveTarget {
                    session_id: first,
                    expected_revision: 0,
                },
                SessionArchiveTarget {
                    session_id: second,
                    expected_revision: revision,
                },
            ]
        };
        text.rename_session(second, "changed".into(), 0)
            .await
            .unwrap();
        assert!(matches!(
            text.archive_sessions(project, batch(0)).await,
            Err(AshError::App(AppError::Conflict))
        ));
        assert!(text.archived(0).await.unwrap().sessions.is_empty());
        assert_eq!(text.read_session(first).await.unwrap().session.revision, 0);
        text.archive_sessions(project, batch(1)).await.unwrap();
        let archived = text.archived(0).await.unwrap().sessions;
        assert_eq!(
            archived
                .iter()
                .map(|row| (row.id, row.revision))
                .collect::<BTreeMap<_, _>>(),
            BTreeMap::from([(first, 1), (second, 2)])
        );
        assert!(text.read_session(untouched).await.is_ok());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn delete_idle_root_without_archiving_closes_only_its_watch() {
        use crate::session_publication::CloseReason;
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let root = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let other = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let mut root_watch = text
            .watch_session(root)
            .await
            .unwrap()
            .start_after_snapshot();
        let mut other_watch = text
            .watch_session(other)
            .await
            .unwrap()
            .start_after_snapshot();
        assert!(matches!(
            text.delete_session(root.session_id, 9).await,
            Err(AshError::App(AppError::Conflict))
        ));
        text.delete_session(root.session_id, 0).await.unwrap();
        assert!(matches!(
            root_watch.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::NotFound,
                ..
            })
        ));
        assert!(text.archived(0).await.unwrap().sessions.is_empty());
        text.rename_session(other.session_id, "仍然打开".into(), 0)
            .await
            .unwrap();
        assert!(matches!(other_watch.recv().await, Some(Delivery::Batch(_))));
        assert!(text
            .create_session(root.session_id, project, None)
            .await
            .is_err());
        assert!(app
            .start_session(
                root.session_id,
                project,
                "fixture/text".into(),
                ash_core::ItemId::new(),
                "again".into()
            )
            .await
            .is_err());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn delete_archived_retires_managed_history_and_closes_watches_after_commit() {
        use crate::session_publication::CloseReason;
        use crate::storage::collaboration::{ChildRequest, ChildSource};
        use ash_core::{Input, InputMode, ItemId};
        use tokio::sync::Semaphore;

        struct Held(Semaphore);
        impl ModelClient for Held {
            fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
                self.0.add_permits(1);
                Ok(Box::pin(futures::stream::pending()))
            }
        }
        let model = Arc::new(Held(Semaphore::new(0)));
        let (app, project) = crate::App::session_fixture(model.clone()).await.unwrap();
        let text = &app;
        let root = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let other = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let source = ItemId::new();
        text.send(
            root.branch_id,
            source,
            Input::user("parent"),
            InputMode::Followup,
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), model.0.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        let current = text
            .read_session(root.session_id)
            .await
            .unwrap()
            .session
            .revision;
        assert!(matches!(
            text.delete_session(root.session_id, current).await,
            Err(AshError::App(AppError::Busy))
        ));
        let child = text
            .create_child(ChildRequest {
                source: ChildSource {
                    scope: root,
                    item: source,
                },
                child: SessionId::new(),
                input_item: ItemId::new(),
                name: "child".into(),
                input: Input::user("child"),
                workspace: None,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), app.stop(root.session_id))
            .await
            .unwrap()
            .unwrap();
        let mut root_watch = text
            .watch_session(root)
            .await
            .unwrap()
            .start_after_snapshot();
        let mut child_watch = text
            .watch_session(child.scope)
            .await
            .unwrap()
            .start_after_snapshot();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        let current = text
            .read_session(root.session_id)
            .await
            .unwrap()
            .session
            .revision;
        text.set_archived(root.session_id, true, current)
            .await
            .unwrap();
        assert!(matches!(root_watch.recv().await, Some(Delivery::Batch(_))));
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::SessionsUpdated { sessions, removed }, CatalogEvent::ArchivesInvalidated]
            if sessions.is_empty() && removed.iter().copied().collect::<BTreeSet<_>>() == BTreeSet::from([root.session_id, child.scope.session_id]))
        );
        let page = text.archived(0).await.unwrap();
        let revision = page
            .sessions
            .iter()
            .find(|row| row.id == root.session_id)
            .unwrap()
            .revision;
        app.store.call(move |c| {
            c.execute_batch("CREATE TABLE retained_delete_test(item TEXT NOT NULL REFERENCES items(id)) STRICT").map_err(db)?;
            c.execute("INSERT INTO retained_delete_test VALUES(?1)", [source.to_string()]).map_err(db)?;
            Ok(())
        }).await.unwrap();
        assert!(text
            .delete_session(root.session_id, revision)
            .await
            .is_err());
        assert_eq!(
            text.archived(0).await.unwrap().sessions[0].id,
            root.session_id
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), root_watch.recv())
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(30), catalog.recv())
                .await
                .is_err()
        );
        app.store
            .call(move |c| {
                c.execute_batch("DELETE FROM retained_delete_test")
                    .map_err(db)?;
                Ok(())
            })
            .await
            .unwrap();
        text.delete_session(root.session_id, revision)
            .await
            .unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert_eq!(&*batch.events, &[CatalogEvent::ArchivesInvalidated]);
        for watch in [&mut root_watch, &mut child_watch] {
            // A child may have an earlier archive-related metadata batch pending.
            let closed = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    match watch.recv().await {
                        Some(Delivery::Batch(_)) => {}
                        closed => break closed,
                    }
                }
            })
            .await
            .unwrap();
            assert!(matches!(
                closed,
                Some(Delivery::Closed {
                    reason: CloseReason::NotFound,
                    ..
                })
            ));
        }
        assert!(text.archived(0).await.unwrap().sessions.is_empty());
        assert!(text.read_session(other.session_id).await.is_ok());
        for scope in [root, child.scope] {
            assert!(matches!(
                text.read_session(scope.session_id).await,
                Err(AshError::App(AppError::NotFound))
            ));
            assert!(text
                .create_session(scope.session_id, project, None)
                .await
                .is_err());
        }
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn archive_pages_recover_closed_detail_with_current_revision() {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let first = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        text.set_archived(first.session_id, true, 0).await.unwrap();
        // Fill one bounded scan window with a sparse archive.
        for _ in 1..ARCHIVE_SCAN_LIMIT {
            text.create_session(SessionId::new(), project, None)
                .await
                .unwrap();
        }
        let last = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let detail = text
            .watch_session(last)
            .await
            .unwrap()
            .start_after_snapshot();
        text.set_archived(last.session_id, true, 0).await.unwrap();
        drop(detail);
        assert!(text.read_session(last.session_id).await.is_err());
        assert!(text.watch_session(last).await.is_err());
        let page = text.archived(0).await.unwrap();
        assert_eq!(page.sessions.len(), 1);
        assert_eq!(page.sessions[0].id, first.session_id);
        let second = text.archived(page.next.unwrap()).await.unwrap();
        assert!(second.next.is_none());
        assert_eq!(second.sessions.len(), 1);
        let row = &second.sessions[0];
        assert_eq!(row.id, last.session_id);
        assert_eq!(row.revision, 1);
        assert!(matches!(
            text.set_archived(row.id, false, 0).await,
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        text.set_archived(row.id, false, row.revision)
            .await
            .unwrap();
        let reopened = text.watch_session(last).await.unwrap();
        assert!(reopened.snapshot().baseline.execution_id.is_none());
        assert!(text
            .archived(page.next.unwrap())
            .await
            .unwrap()
            .sessions
            .is_empty());
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn archive_removes_and_restores_without_deleting_or_advancing_queue() {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let scope = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        let opening = text.watch_session(scope).await.unwrap();
        let version = opening.snapshot().baseline.queue.version;
        let mut session = opening.start_after_snapshot();
        text.set_archived(scope.session_id, true, 0).await.unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::SessionsUpdated { sessions, removed }, CatalogEvent::ArchivesInvalidated] if sessions.is_empty() && removed.as_slice() == [scope.session_id])
        );
        let Some(Delivery::Batch(batch)) = session.recv().await else {
            panic!("session closed")
        };
        assert!(
            matches!(&batch.events[..], [Event::SessionUpdated(summary)] if summary.session.archived && summary.session.revision == 1)
        );
        assert!(text
            .open_catalog()
            .await
            .unwrap()
            .snapshot()
            .sessions
            .is_empty());
        text.set_archived(scope.session_id, false, 1).await.unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::SessionsUpdated { sessions, removed }, CatalogEvent::ArchivesInvalidated] if sessions.len() == 1 && sessions[0].session.id == scope.session_id && removed.is_empty())
        );
        assert_eq!(
            text.watch_session(scope)
                .await
                .unwrap()
                .snapshot()
                .baseline
                .queue
                .version,
            version
        );
        text.set_archived(scope.session_id, false, 2).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), catalog.recv())
                .await
                .is_err()
        );
        assert!(matches!(
            text.set_archived(scope.session_id, true, 1).await,
            Err(ash_core::AshError::App(AppError::Conflict))
        ));
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn project_changes_publish_ordered_full_lists_without_session_updates() {
        let (app, first) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let scope = text
            .create_session(SessionId::new(), first, None)
            .await
            .unwrap();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        let directory = tempfile::tempdir().unwrap();
        let second = text
            .create_project(directory.path().to_path_buf(), Some("second".into()))
            .await
            .unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::ProjectsUpdated(projects)] if projects.iter().map(|p| p.id).collect::<Vec<_>>() == [first, second.id])
        );
        text.reorder_project(second.id, Some(first)).await.unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::ProjectsUpdated(projects)] if projects.iter().map(|p| p.id).collect::<Vec<_>>() == [second.id, first])
        );
        text.reorder_project(second.id, Some(first)).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), catalog.recv())
                .await
                .is_err()
        );
        assert_eq!(
            text.open_catalog().await.unwrap().snapshot().sessions[0]
                .session
                .id,
            scope.session_id
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn removing_and_reregistering_project_only_changes_visibility() {
        let (app, _) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let directory = tempfile::tempdir().unwrap();
        let project = text
            .create_project(directory.path().to_path_buf(), None)
            .await
            .unwrap();
        let scope = text
            .create_session(SessionId::new(), project.id, None)
            .await
            .unwrap();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        text.remove_project(project.id).await.unwrap();
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::ProjectsUpdated(_), CatalogEvent::SessionsUpdated { sessions, removed }] if sessions.is_empty() && removed.as_slice() == [scope.session_id])
        );
        assert!(text
            .open_catalog()
            .await
            .unwrap()
            .snapshot()
            .sessions
            .is_empty());
        let reopened = text
            .create_project(directory.path().to_path_buf(), None)
            .await
            .unwrap();
        assert_eq!(reopened.id, project.id);
        let Some(Delivery::Batch(batch)) = catalog.recv().await else {
            panic!("catalog closed")
        };
        assert!(
            matches!(&batch.events[..], [CatalogEvent::ProjectsUpdated(_), CatalogEvent::SessionsUpdated { sessions, removed }] if sessions.len() == 1 && sessions[0].session.id == scope.session_id && removed.is_empty())
        );
        assert_eq!(
            text.watch_session(scope)
                .await
                .unwrap()
                .snapshot()
                .summary
                .as_ref()
                .unwrap()
                .session
                .revision,
            0
        );
        app.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn uncertain_commit_invalidates_catalog_and_session_watches() {
        use crate::session_publication::CloseReason;
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let text = &app;
        let scope = text
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let mut catalog = text.open_catalog().await.unwrap().start_after_snapshot();
        let mut session = text
            .watch_session(scope)
            .await
            .unwrap()
            .start_after_snapshot();
        app.store
            .call(|c| {
                c.commit_hook(Some(|| true)).map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(matches!(
            text.rename_project(project, Some("rejected".into())).await,
            Err(ash_core::AshError::App(AppError::OutcomeUnknown))
        ));
        assert!(matches!(
            catalog.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
        assert!(matches!(
            session.recv().await,
            Some(Delivery::Closed {
                reason: CloseReason::StorageUnavailable,
                ..
            })
        ));
        app.store
            .call(|c| {
                c.commit_hook(None::<fn() -> bool>)
                    .map_err(super::super::db)?;
                Ok(())
            })
            .await
            .unwrap();
        app.shutdown().await.unwrap();
    }
}
