//! Offline import of schema-47 foundation facts into the Item preview candidate.
//!
//! This slice imports projects, preferences, tombstones, retained session and
//! branch shells, workspace bindings, and Bot declarations. It does not import
//! history, queue entries, receipts, or schedules. The caller owns the candidate
//! transaction and supplies a [`Plan`] built from the same source snapshot.

use crate::flat_session_plan::Plan;
use ash_core::{BranchId, ProjectId, SessionId};
use rusqlite::{params, Connection, Transaction};
use std::collections::HashSet;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("source sessions do not match the validated plan scope")]
    SessionScope,
    #[error("source branch {0} does not match the validated plan")]
    BranchScope(BranchId),
    #[error("source session {0} has unsupported dispatch state {1}")]
    Dispatch(SessionId, String),
    #[error("source session {0} has invalid origin JSON")]
    Origin(SessionId),
    #[error("retained session {0} has no workspace binding")]
    Workspace(SessionId),
    #[error("source Bot declaration does not match the validated plan scope")]
    BotScope,
    #[error("candidate foundation tables must be empty")]
    TargetOccupied,
    #[error("candidate foundation import requires foreign_keys=ON")]
    TargetForeignKeys,
    #[error("foundation import readback changed persisted row counts")]
    Roundtrip,
    #[error("invalid foundation identity: {0}")]
    Identity(String),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
}

#[derive(serde::Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Report {
    pub projects: usize,
    pub preferences: usize,
    pub tombstones: usize,
    pub sessions: usize,
    pub branches: usize,
    pub session_workspaces: usize,
    pub bots: usize,
    pub bot_workspaces: usize,
    pub bot_allowed_projects: usize,
    pub excluded_sessions: usize,
    pub excluded_bots: usize,
    pub excluded_session_workspaces: usize,
    pub excluded_bot_workspaces: usize,
    pub excluded_bot_allowed_projects: usize,
    pub remapped_paused: usize,
    #[serde(skip)]
    pub retained_bots: Vec<SessionId>,
}

#[derive(Debug)]
struct Project {
    id: ProjectId,
    directory: String,
    name: Option<String>,
    sort_order: i64,
    archived: bool,
}

#[derive(Debug)]
struct Session {
    id: SessionId,
    project_id: ProjectId,
    parent_id: Option<SessionId>,
    root_id: SessionId,
    selected_branch_id: BranchId,
    name: String,
    title: Option<String>,
    config: String,
    origin: Option<String>,
    archived: bool,
    revision: i64,
    created_at: String,
    updated_at: String,
    dispatch_state: String,
}

#[derive(Debug)]
struct Bot {
    session_id: SessionId,
    enabled: bool,
    creation_spec: String,
    model_override: Option<String>,
}

/// Import foundation facts into the caller-owned candidate transaction.
///
/// `plan.selected` defines retained sessions and `plan.excluded_channel_sessions`
/// defines the excluded channel tree; together they must partition the source
/// sessions. Branch shells use the plan's append high-water marks but leave
/// heads, forks, provider floors, and history empty. Session execution, consumed
/// input, and last-result fields also remain empty. `usage` starts as the same
/// empty [`ash_core::Usage`] shell used for new preview sessions. Bot thread rows
/// are not imported because their sessions belong to the excluded channel tree.
///
/// Legacy `queued` and `resume` dispatch states map to `paused`: they preserve
/// the no-dispatch authorization boundary without granting a new run. Active
/// Run facts remain the responsibility of later history/recovery slices. No
/// [`flat_session_plan::Placement`] is consumed or rewritten here.
///
/// The helper never commits. On error the caller rolls back the complete
/// candidate. The caller supplies the Item layout with foreign keys
/// enabled and empty foundation tables.
pub(super) fn import(
    source: &Connection,
    target: &Transaction<'_>,
    plan: &Plan,
) -> Result<Report, Error> {
    let foreign_keys: bool = target.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    if !foreign_keys {
        return Err(Error::TargetForeignKeys);
    }
    require_empty_target(target)?;

    let projects = read_projects(source)?;
    let preferences = read_preferences(source)?;
    let tombstones = read_tombstones(source)?;
    let source_sessions = read_sessions(source)?;
    classify_sessions(&source_sessions, plan)?;
    let mut sessions: Vec<_> = source_sessions
        .into_iter()
        .filter(|session| plan.selected.contains_key(&session.id))
        .collect();
    sessions.sort_by_key(|session| (session.parent_id.is_some(), session.id));
    validate_sessions(&sessions, plan)?;

    let source_bots = read_bots(source)?;
    let source_bot_ids: HashSet<_> = source_bots.iter().map(|bot| bot.session_id).collect();
    let mut bots = Vec::new();
    let mut excluded_bots = 0;
    for bot in source_bots {
        if plan.selected.contains_key(&bot.session_id) {
            bots.push(bot);
        } else if plan.excluded_channel_sessions.contains(&bot.session_id) {
            excluded_bots += 1;
        } else {
            return Err(Error::BotScope);
        }
    }

    let mut session_workspaces = Vec::new();
    let mut excluded_session_workspaces = 0;
    for (session, project) in read_session_workspaces(source)? {
        if plan.selected.contains_key(&session) {
            session_workspaces.push((session, project));
        } else if plan.excluded_channel_sessions.contains(&session) {
            excluded_session_workspaces += 1;
        } else {
            return Err(Error::SessionScope);
        }
    }
    let workspace_sessions: HashSet<_> = session_workspaces.iter().map(|(id, _)| *id).collect();
    if workspace_sessions != plan.selected.keys().copied().collect() {
        let missing = plan
            .selected
            .keys()
            .find(|session| !workspace_sessions.contains(session))
            .copied()
            .ok_or(Error::SessionScope)?;
        return Err(Error::Workspace(missing));
    }

    let mut bot_workspaces = Vec::new();
    let mut excluded_bot_workspaces = 0;
    for (project, bot) in read_bot_workspaces(source)? {
        match bot {
            None => bot_workspaces.push((project, None)),
            Some(bot) if plan.selected.contains_key(&bot) => {
                bot_workspaces.push((project, Some(bot)))
            }
            Some(bot) if plan.excluded_channel_sessions.contains(&bot) => {
                excluded_bot_workspaces += 1
            }
            Some(_) => return Err(Error::BotScope),
        }
        if let Some(bot) = bot {
            if !source_bot_ids.contains(&bot) {
                return Err(Error::BotScope);
            }
        }
    }

    let mut bot_allowed_projects = Vec::new();
    let mut excluded_bot_allowed_projects = 0;
    for (bot, project) in read_bot_allowed_projects(source)? {
        if !source_bot_ids.contains(&bot) {
            return Err(Error::BotScope);
        }
        if plan.selected.contains_key(&bot) {
            bot_allowed_projects.push((bot, project));
        } else if plan.excluded_channel_sessions.contains(&bot) {
            excluded_bot_allowed_projects += 1;
        } else {
            return Err(Error::BotScope);
        }
    }

    let mut retained_bots: Vec<_> = bots.iter().map(|bot| bot.session_id).collect();
    retained_bots.sort_unstable();
    let empty_usage = serde_json::to_string(&ash_core::Usage::default())?;
    let mut remapped_paused = 0;

    for project in &projects {
        target.execute(
            "INSERT INTO projects(id,directory,name,sort_order,archived)
             VALUES(?1,?2,?3,?4,?5)",
            params![
                project.id.to_string(),
                project.directory,
                project.name,
                project.sort_order,
                project.archived
            ],
        )?;
    }
    for (key, value) in &preferences {
        target.execute(
            "INSERT INTO preferences(key,value) VALUES(?1,?2)",
            params![key, value],
        )?;
    }
    for session in &tombstones {
        target.execute(
            "INSERT INTO session_tombstones(session_id) VALUES(?1)",
            [session],
        )?;
    }
    for session in &sessions {
        let dispatch_state = match session.dispatch_state.as_str() {
            "idle" => "idle",
            "paused" => "paused",
            "queued" | "resume" => {
                remapped_paused += 1;
                "paused"
            }
            other => return Err(Error::Dispatch(session.id, other.into())),
        };
        target.execute(
            "INSERT INTO sessions
                (id,project_id,parent_id,root_id,selected_branch_id,name,title,config,origin,
                 archived,revision,created_at,updated_at,usage,dispatch_state,execution_id,
                 execution_branch_id,started_at,consumed_through,last_result)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,
                    NULL,NULL,NULL,NULL,NULL)",
            params![
                session.id.to_string(),
                session.project_id.to_string(),
                session.parent_id.map(|id| id.to_string()),
                session.root_id.to_string(),
                plan.selected[&session.id].to_string(),
                session.name,
                session.title,
                session.config,
                session.origin,
                session.archived,
                session.revision,
                session.created_at,
                session.updated_at,
                empty_usage,
                dispatch_state
            ],
        )?;
    }
    for (branch, value) in &plan.branches {
        target.execute(
            "INSERT INTO branches
                (id,session_id,head_span_id,head_position,history_head,next_position,
                 next_queue,resume_through,queue_version,provider_floor)
             VALUES(?1,?2,NULL,NULL,NULL,?3,?4,0,0,NULL)",
            params![
                branch.to_string(),
                value.session.to_string(),
                value.next_position,
                value.next_queue
            ],
        )?;
    }
    for (session, project) in &session_workspaces {
        target.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            params![session.to_string(), project.to_string()],
        )?;
    }
    for bot in &bots {
        target.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec,model_override)
             VALUES(?1,?2,?3,?4)",
            params![
                bot.session_id.to_string(),
                bot.enabled,
                bot.creation_spec,
                bot.model_override
            ],
        )?;
    }
    for (project, bot) in &bot_workspaces {
        target.execute(
            "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
            params![project.to_string(), bot.map(|id| id.to_string())],
        )?;
    }
    for (bot, project) in &bot_allowed_projects {
        target.execute(
            "INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(?1,?2)",
            params![bot.to_string(), project.to_string()],
        )?;
    }

    let report = Report {
        projects: projects.len(),
        preferences: preferences.len(),
        tombstones: tombstones.len(),
        sessions: sessions.len(),
        branches: plan.branches.len(),
        session_workspaces: session_workspaces.len(),
        bots: bots.len(),
        bot_workspaces: bot_workspaces.len(),
        bot_allowed_projects: bot_allowed_projects.len(),
        excluded_sessions: plan.excluded_channel_sessions.len(),
        excluded_bots,
        excluded_session_workspaces,
        excluded_bot_workspaces,
        excluded_bot_allowed_projects,
        remapped_paused,
        retained_bots,
    };
    verify_counts(target, &report)?;
    Ok(report)
}

fn require_empty_target(target: &Transaction<'_>) -> Result<(), Error> {
    let occupied: bool = target.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects)
            OR EXISTS(SELECT 1 FROM preferences)
            OR EXISTS(SELECT 1 FROM session_tombstones)
            OR EXISTS(SELECT 1 FROM sessions)
            OR EXISTS(SELECT 1 FROM branches)
            OR EXISTS(SELECT 1 FROM session_workspaces)
            OR EXISTS(SELECT 1 FROM bots)
            OR EXISTS(SELECT 1 FROM bot_workspaces)
            OR EXISTS(SELECT 1 FROM bot_allowed_projects)",
        [],
        |row| row.get(0),
    )?;
    if occupied {
        Err(Error::TargetOccupied)
    } else {
        Ok(())
    }
}

fn classify_sessions(sessions: &[Session], plan: &Plan) -> Result<HashSet<SessionId>, Error> {
    let source: HashSet<_> = sessions.iter().map(|session| session.id).collect();
    let retained: HashSet<_> = plan.selected.keys().copied().collect();
    let classified: HashSet<_> = retained
        .union(&plan.excluded_channel_sessions)
        .copied()
        .collect();
    if !retained.is_disjoint(&plan.excluded_channel_sessions) || classified != source {
        return Err(Error::SessionScope);
    }
    for (session, branch) in &plan.selected {
        if !plan
            .branches
            .get(branch)
            .is_some_and(|value| value.session == *session)
        {
            return Err(Error::BranchScope(*branch));
        }
    }
    if plan
        .branches
        .iter()
        .any(|(_, branch)| !retained.contains(&branch.session))
    {
        return Err(Error::SessionScope);
    }
    Ok(retained)
}

fn validate_sessions(sessions: &[Session], plan: &Plan) -> Result<(), Error> {
    let retained: HashSet<_> = plan.selected.keys().copied().collect();
    for session in sessions {
        if session.selected_branch_id != plan.selected[&session.id] {
            return Err(Error::BranchScope(session.selected_branch_id));
        }
        if session.parent_id.is_some_and(|id| !retained.contains(&id))
            || !retained.contains(&session.root_id)
        {
            return Err(Error::SessionScope);
        }
        if session
            .origin
            .as_deref()
            .is_some_and(|raw| serde_json::from_str::<crate::records::Origin>(raw).is_err())
        {
            return Err(Error::Origin(session.id));
        }
        if !matches!(
            session.dispatch_state.as_str(),
            "idle" | "paused" | "queued" | "resume"
        ) {
            return Err(Error::Dispatch(session.id, session.dispatch_state.clone()));
        }
    }
    Ok(())
}

fn verify_counts(target: &Transaction<'_>, report: &Report) -> Result<(), Error> {
    let actual: (i64, i64, i64, i64, i64, i64, i64, i64, i64) = target.query_row(
        "SELECT
            (SELECT count(*) FROM projects),
            (SELECT count(*) FROM preferences),
            (SELECT count(*) FROM session_tombstones),
            (SELECT count(*) FROM sessions),
            (SELECT count(*) FROM branches),
            (SELECT count(*) FROM session_workspaces),
            (SELECT count(*) FROM bots),
            (SELECT count(*) FROM bot_workspaces),
            (SELECT count(*) FROM bot_allowed_projects)",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ))
        },
    )?;
    let expected = (
        report.projects,
        report.preferences,
        report.tombstones,
        report.sessions,
        report.branches,
        report.session_workspaces,
        report.bots,
        report.bot_workspaces,
        report.bot_allowed_projects,
    );
    if actual.0 != expected.0 as i64
        || actual.1 != expected.1 as i64
        || actual.2 != expected.2 as i64
        || actual.3 != expected.3 as i64
        || actual.4 != expected.4 as i64
        || actual.5 != expected.5 as i64
        || actual.6 != expected.6 as i64
        || actual.7 != expected.7 as i64
        || actual.8 != expected.8 as i64
    {
        return Err(Error::Roundtrip);
    }
    Ok(())
}

fn rows<T>(
    db: &Connection,
    sql: &str,
    mut decode: impl FnMut(&rusqlite::Row<'_>) -> std::result::Result<T, Error>,
) -> std::result::Result<Vec<T>, Error> {
    let mut statement = db.prepare(sql)?;
    let mut rows = statement.query([])?;
    let mut decoded = Vec::new();
    while let Some(row) = rows.next()? {
        decoded.push(decode(row)?);
    }
    Ok(decoded)
}

fn identity<T: std::str::FromStr + std::fmt::Display>(raw: String) -> Result<T, Error> {
    let parsed: T = raw.parse().map_err(|_| Error::Identity(raw.clone()))?;
    if parsed.to_string() != raw {
        return Err(Error::Identity(raw));
    }
    Ok(parsed)
}

fn read_projects(db: &Connection) -> Result<Vec<Project>, Error> {
    rows(
        db,
        "SELECT id,directory,name,sort_order,archived FROM projects ORDER BY id",
        |row| {
            Ok(Project {
                id: identity(row.get(0)?)?,
                directory: row.get(1)?,
                name: row.get(2)?,
                sort_order: row.get(3)?,
                archived: row.get(4)?,
            })
        },
    )
}

fn read_preferences(db: &Connection) -> Result<Vec<(String, String)>, Error> {
    rows(
        db,
        "SELECT key,value FROM preferences ORDER BY key",
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

fn read_tombstones(db: &Connection) -> Result<Vec<String>, Error> {
    rows(
        db,
        "SELECT session_id FROM session_tombstones ORDER BY session_id",
        |row| Ok(row.get(0)?),
    )
}

fn read_sessions(db: &Connection) -> Result<Vec<Session>, Error> {
    rows(
        db,
        "SELECT id,project_id,parent_id,root_id,selected_branch_id,name,title,config,
                origin,archived,revision,created_at,updated_at,dispatch_state
         FROM sessions ORDER BY id",
        |row| {
            Ok(Session {
                id: identity(row.get(0)?)?,
                project_id: identity(row.get(1)?)?,
                parent_id: row.get::<_, Option<String>>(2)?.map(identity).transpose()?,
                root_id: identity(row.get(3)?)?,
                selected_branch_id: identity(row.get(4)?)?,
                name: row.get(5)?,
                title: row.get(6)?,
                config: row.get(7)?,
                origin: row.get(8)?,
                archived: row.get(9)?,
                revision: row.get(10)?,
                created_at: row.get(11)?,
                updated_at: row.get(12)?,
                dispatch_state: row.get(13)?,
            })
        },
    )
}

fn read_bots(db: &Connection) -> Result<Vec<Bot>, Error> {
    rows(
        db,
        "SELECT session_id,enabled,creation_spec,model_override FROM bots ORDER BY session_id",
        |row| {
            Ok(Bot {
                session_id: identity(row.get(0)?)?,
                enabled: row.get(1)?,
                creation_spec: row.get(2)?,
                model_override: row.get(3)?,
            })
        },
    )
}

fn read_session_workspaces(db: &Connection) -> Result<Vec<(SessionId, ProjectId)>, Error> {
    rows(
        db,
        "SELECT session_id,project_id FROM session_workspaces ORDER BY session_id",
        |row| Ok((identity(row.get(0)?)?, identity(row.get(1)?)?)),
    )
}

fn read_bot_workspaces(db: &Connection) -> Result<Vec<(ProjectId, Option<SessionId>)>, Error> {
    rows(
        db,
        "SELECT project_id,bot_id FROM bot_workspaces ORDER BY project_id",
        |row| {
            Ok((
                identity(row.get(0)?)?,
                row.get::<_, Option<String>>(1)?.map(identity).transpose()?,
            ))
        },
    )
}

fn read_bot_allowed_projects(db: &Connection) -> Result<Vec<(SessionId, ProjectId)>, Error> {
    rows(
        db,
        "SELECT bot_id,project_id FROM bot_allowed_projects ORDER BY bot_id,project_id",
        |row| Ok((identity(row.get(0)?)?, identity(row.get(1)?)?)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::BranchId;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn session_config() -> String {
        let raw = serde_json::to_string(&ash_agent::AgentConfig::new(
            ash_core::ModelId::new("fixture/model"),
            None,
            None,
        ))
        .unwrap();
        format!(" \n{raw}\t ")
    }

    fn creation_spec(bot: SessionId) -> String {
        json!({
            "id": bot,
            "config": {
                "name": "fixture",
                "enabled": true,
                "model": null,
                "profile": {
                    "description": "",
                    "instructions": "",
                    "tools": [],
                    "skills": [],
                    "mcp_servers": []
                },
                "allowed_projects": []
            }
        })
        .to_string()
    }

    struct Fixture {
        db: Connection,
        project: ProjectId,
        excluded_project: ProjectId,
        ordinary: SessionId,
        bot: SessionId,
        child: SessionId,
        channel: SessionId,
        channel_child: SessionId,
        branches: BTreeMap<SessionId, BranchId>,
    }

    impl Fixture {
        fn plan(&self) -> Plan {
            crate::flat_session_plan::build(&self.db).unwrap()
        }
    }

    fn source_fixture() -> Fixture {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        let tx = db.transaction().unwrap();
        crate::initialize_schema(&tx).unwrap();
        let project = ProjectId::new();
        let excluded_project = ProjectId::new();
        tx.execute(
            "INSERT INTO projects(id,directory,name,sort_order,archived)
             VALUES(?1,'/fixture/main','Main',3,0)",
            [project.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO projects(id,directory,name,sort_order,archived)
             VALUES(?1,'/fixture/excluded',NULL,0,1)",
            [excluded_project.to_string()],
        )
        .unwrap();
        tx.execute_batch(
            "INSERT INTO preferences VALUES('raw','  keep  ');
             INSERT INTO preferences VALUES('theme','dark');
             INSERT INTO session_tombstones VALUES('deleted-session');
             INSERT INTO session_tombstones VALUES('another-deleted');",
        )
        .unwrap();

        let ordinary = SessionId::new();
        let bot = SessionId::new();
        let child = SessionId::new();
        let channel = SessionId::new();
        let channel_child = SessionId::new();
        let mut branches = BTreeMap::new();
        let config = session_config();
        for (id, parent, next_queue, origin, archived, revision) in [
            (
                ordinary,
                None,
                1,
                Some("{ \"session_id\" : \"99999999-9999-4999-8999-999999999999\" }"),
                true,
                4,
            ),
            (bot, None, 5, None, false, 2),
            (child, Some(bot), 2, None, false, 3),
            (channel, None, 3, None, false, 1),
            (channel_child, Some(channel), 4, None, false, 1),
        ] {
            let branch = BranchId::new();
            branches.insert(id, branch);
            let root = parent.unwrap_or(id);
            let project_id = if id == channel || id == channel_child {
                excluded_project
            } else {
                project
            };
            tx.execute(
                "INSERT INTO sessions
                    (id,project_id,parent_id,root_id,selected_branch_id,name,title,config,
                     origin,archived,revision,created_at,updated_at,dispatch_state)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'idle')",
                params![
                    id.to_string(),
                    project_id.to_string(),
                    parent.map(|id| id.to_string()),
                    root.to_string(),
                    branch.to_string(),
                    format!("session {id}"),
                    (id == ordinary).then(|| "title".to_string()),
                    config,
                    origin,
                    archived,
                    revision,
                    "2026-01-01T00:00:00Z",
                    "2026-01-02T00:00:00Z"
                ],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO branches(id,session_id,request,next_queue)
                 VALUES(?1,?2,'null',?3)",
                params![branch.to_string(), id.to_string(), next_queue],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
                params![id.to_string(), project_id.to_string()],
            )
            .unwrap();
        }
        tx.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec,model_override)
             VALUES(?1,1,?2,'fixture/override')",
            params![bot.to_string(), creation_spec(bot)],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,'{}')",
            [channel.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_threads(session_id,owner_id) VALUES(?1,?2)",
            params![channel.to_string(), bot.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
            params![project.to_string(), bot.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_workspaces(project_id,bot_id) VALUES(?1,?2)",
            params![excluded_project.to_string(), channel.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(?1,?2)",
            params![bot.to_string(), project.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_allowed_projects(bot_id,project_id) VALUES(?1,?2)",
            params![channel.to_string(), excluded_project.to_string()],
        )
        .unwrap();
        tx.commit().unwrap();
        Fixture {
            db,
            project,
            excluded_project,
            ordinary,
            bot,
            child,
            channel,
            channel_child,
            branches,
        }
    }

    fn target_fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        crate::initialize_flat_preview(&db).unwrap();
        db
    }

    #[test]
    fn import_copies_foundation_rows_and_plan_branch_shells() {
        let fixture = source_fixture();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();

        let report = import(&fixture.db, &tx, &plan).unwrap();

        assert_eq!(
            report,
            Report {
                projects: 2,
                preferences: 2,
                tombstones: 2,
                sessions: 3,
                branches: 3,
                session_workspaces: 3,
                bots: 1,
                bot_workspaces: 1,
                bot_allowed_projects: 1,
                excluded_sessions: 2,
                excluded_bots: 1,
                excluded_session_workspaces: 2,
                excluded_bot_workspaces: 1,
                excluded_bot_allowed_projects: 1,
                remapped_paused: 0,
                retained_bots: vec![fixture.bot],
            }
        );
        assert_eq!(
            tx.query_row(
                "SELECT directory,name,sort_order,archived FROM projects WHERE id=?1",
                [fixture.project.to_string()],
                |row| Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, bool>(3)?
                )),
            )
            .unwrap(),
            ("/fixture/main".into(), Some("Main".into()), 3, false)
        );
        assert_eq!(
            tx.query_row(
                "SELECT key,value FROM preferences ORDER BY key",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .unwrap(),
            ("raw".into(), "  keep  ".into())
        );
        assert_eq!(
            tx.query_row("SELECT count(*) FROM session_tombstones", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        let branch = &plan.branches[&fixture.branches[&fixture.bot]];
        assert_eq!(
            tx.query_row(
                "SELECT head_span_id,head_position,history_head,next_position,next_queue,
                        resume_through,queue_version,provider_floor
                 FROM branches WHERE id=?1",
                [fixture.branches[&fixture.bot].to_string()],
                |row| Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<i64>>(7)?
                )),
            )
            .unwrap(),
            (
                None,
                None,
                None,
                branch.next_position,
                branch.next_queue,
                0,
                0,
                None
            )
        );
        tx.commit().unwrap();
    }

    #[test]
    fn import_excludes_channel_session_tree_and_bot_declarations() {
        let fixture = source_fixture();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();
        import(&fixture.db, &tx, &plan).unwrap();

        for excluded in [fixture.channel, fixture.channel_child] {
            assert!(!tx
                .prepare("SELECT 1 FROM sessions WHERE id=?1")
                .unwrap()
                .exists([excluded.to_string()])
                .unwrap());
        }
        assert_eq!(
            tx.query_row("SELECT count(*) FROM bots", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            tx.query_row(
                "SELECT count(*) FROM bot_workspaces WHERE project_id=?1",
                [fixture.excluded_project.to_string()],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        tx.commit().unwrap();
    }

    #[test]
    fn import_preserves_origin_and_initializes_empty_usage_shell() {
        let fixture = source_fixture();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();
        import(&fixture.db, &tx, &plan).unwrap();

        assert_eq!(
            tx.query_row(
                "SELECT origin,usage,dispatch_state,execution_id,last_result
                 FROM sessions WHERE id=?1",
                [fixture.ordinary.to_string()],
                |row| Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?
                )),
            )
            .unwrap(),
            (
                Some("{ \"session_id\" : \"99999999-9999-4999-8999-999999999999\" }".into()),
                serde_json::to_string(&ash_core::Usage::default()).unwrap(),
                "idle".into(),
                None,
                None
            )
        );
        tx.commit().unwrap();
    }

    #[test]
    fn import_maps_legacy_queued_and_resume_to_paused_without_dispatch() {
        let fixture = source_fixture();
        fixture
            .db
            .execute(
                "UPDATE sessions SET dispatch_state='queued' WHERE id=?1",
                [fixture.ordinary.to_string()],
            )
            .unwrap();
        fixture
            .db
            .execute(
                "UPDATE sessions SET dispatch_state='resume' WHERE id=?1",
                [fixture.child.to_string()],
            )
            .unwrap();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();

        let report = import(&fixture.db, &tx, &plan).unwrap();

        assert_eq!(report.remapped_paused, 2);
        assert_eq!(
            tx.query_row(
                "SELECT count(*) FROM sessions WHERE dispatch_state='paused' AND execution_id IS NULL",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        tx.commit().unwrap();
    }

    #[test]
    fn import_rejects_invalid_origin_before_writing() {
        let fixture = source_fixture();
        fixture
            .db
            .execute(
                "UPDATE sessions SET origin='not-json' WHERE id=?1",
                [fixture.ordinary.to_string()],
            )
            .unwrap();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();

        let error = import(&fixture.db, &tx, &plan).unwrap_err();

        assert!(matches!(error, Error::Origin(session) if session == fixture.ordinary));
        tx.rollback().unwrap();
        assert_eq!(
            target
                .query_row("SELECT count(*) FROM projects", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn import_rejects_json_without_typed_origin_semantics() {
        let fixture = source_fixture();
        fixture
            .db
            .execute(
                "UPDATE sessions SET origin=?1 WHERE id=?2",
                params![
                    "{\"kind\":\"fixture\",\"value\":7}",
                    fixture.ordinary.to_string()
                ],
            )
            .unwrap();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();

        let error = import(&fixture.db, &tx, &plan).unwrap_err();

        assert!(matches!(error, Error::Origin(session) if session == fixture.ordinary));
    }

    #[test]
    fn import_rejects_unclassified_source_session() {
        let fixture = source_fixture();
        let plan = fixture.plan();
        let extra = SessionId::new();
        let branch = BranchId::new();
        let tx = fixture.db.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO sessions
                (id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
             VALUES(?1,?2,?1,?3,'extra',?4,'2026-01-01','2026-01-02')",
            params![
                extra.to_string(),
                fixture.project.to_string(),
                branch.to_string(),
                session_config()
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO branches(id,session_id,request,next_queue) VALUES(?1,?2,'null',1)",
            params![branch.to_string(), extra.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO session_workspaces VALUES(?1,?2)",
            params![extra.to_string(), fixture.project.to_string()],
        )
        .unwrap();
        tx.commit().unwrap();
        let mut target = target_fixture();
        let target_tx = target.transaction().unwrap();

        let error = import(&fixture.db, &target_tx, &plan).unwrap_err();

        assert!(matches!(error, Error::SessionScope));
    }

    #[test]
    fn import_rejects_missing_retained_workspace() {
        let fixture = source_fixture();
        fixture
            .db
            .execute(
                "DELETE FROM session_workspaces WHERE session_id=?1",
                [fixture.ordinary.to_string()],
            )
            .unwrap();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();

        let error = import(&fixture.db, &tx, &plan).unwrap_err();

        assert!(matches!(error, Error::Workspace(session) if session == fixture.ordinary));
    }

    #[test]
    fn import_rejects_occupied_candidate_foundation() {
        let fixture = source_fixture();
        let plan = fixture.plan();
        let mut target = target_fixture();
        target
            .execute(
                "INSERT INTO projects(id,directory) VALUES('occupied','/occupied')",
                [],
            )
            .unwrap();
        let tx = target.transaction().unwrap();

        let error = import(&fixture.db, &tx, &plan).unwrap_err();

        assert!(matches!(error, Error::TargetOccupied));
    }

    #[test]
    fn import_does_not_stage_history_queue_receipts_or_schedules() {
        let fixture = source_fixture();
        let plan = fixture.plan();
        let mut target = target_fixture();
        let tx = target.transaction().unwrap();
        import(&fixture.db, &tx, &plan).unwrap();

        let empty: bool = tx
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM history_spans)
                    AND NOT EXISTS(SELECT 1 FROM items)
                    AND NOT EXISTS(SELECT 1 FROM item_images)
                    AND NOT EXISTS(SELECT 1 FROM branch_marks)
                    AND NOT EXISTS(SELECT 1 FROM queue)
                    AND NOT EXISTS(SELECT 1 FROM session_starts)
                    AND NOT EXISTS(SELECT 1 FROM flat_agent_creations)
                    AND NOT EXISTS(SELECT 1 FROM bot_schedules)
                    AND NOT EXISTS(SELECT 1 FROM bot_schedule_runs)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(empty);
        tx.commit().unwrap();
    }
}
