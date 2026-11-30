//! Unchanged base facts shared by source inspection and the isolated target database.
use super::{db, id, integer, project, query, session, Result};
use crate::{Project, Session};
use ash_core::{ProjectId, SessionId, TurnBranch};
use rusqlite::{params, Connection, Transaction};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectRecord {
    pub project: Project,
    pub sort_order: i64,
}

/// Preserve the original private JSON columns, including historical provenance keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionJson {
    pub session_id: SessionId,
    pub config: String,
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Foundation {
    pub projects: Vec<ProjectRecord>,
    pub sessions: Vec<Session>,
    pub session_json: Vec<SessionJson>,
    pub preferences: Vec<(String, String)>,
    pub workspaces: Vec<(SessionId, ProjectId)>,
}

pub(crate) fn read(c: &Connection) -> Result<Foundation> {
    Ok(Foundation {
        projects: query(c, "SELECT * FROM projects ORDER BY id", [], |row| {
            Ok(ProjectRecord {
                project: project(row)?,
                sort_order: row.get("sort_order")?,
            })
        })?,
        sessions: query(c, "SELECT * FROM sessions ORDER BY id", [], session)?,
        session_json: query(
            c,
            "SELECT id,config,origin FROM sessions ORDER BY id",
            [],
            |row| {
                Ok(SessionJson {
                    session_id: id(row, "id")?,
                    config: row.get("config")?,
                    origin: row.get("origin")?,
                })
            },
        )?,
        preferences: query(
            c,
            "SELECT key,value FROM preferences ORDER BY key",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?,
        workspaces: query(
            c,
            "SELECT session_id,project_id FROM session_workspaces ORDER BY session_id",
            [],
            |row| Ok((id(row, "session_id")?, id(row, "project_id")?)),
        )?,
    })
}

pub(crate) fn validate(facts: &Foundation, branches: &[TurnBranch]) -> Result<()> {
    let projects: HashSet<_> = facts.projects.iter().map(|row| row.project.id).collect();
    let sessions: HashMap<_, _> = facts.sessions.iter().map(|row| (row.id, row)).collect();
    let json: HashMap<_, _> = facts
        .session_json
        .iter()
        .map(|row| (row.session_id, row))
        .collect();
    let branches: HashMap<_, _> = branches.iter().map(|row| (row.id, row)).collect();
    let workspaces: HashMap<_, _> = facts.workspaces.iter().copied().collect();
    if projects.len() != facts.projects.len()
        || sessions.len() != facts.sessions.len()
        || json.len() != facts.session_json.len()
        || json.len() != sessions.len()
        || workspaces.len() != facts.workspaces.len()
        || workspaces.len() != sessions.len()
    {
        return Err(db(
            "base fact identities or workspace bindings are incomplete",
        ));
    }
    for value in &facts.sessions {
        let raw = json
            .get(&value.id)
            .ok_or_else(|| db("missing original session JSON"))?;
        let config: ash_agent::AgentConfig = super::legacy_agent_config(&raw.config).map_err(db)?;
        let origin: Option<crate::Origin> = raw
            .origin
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(db)?;
        if config != value.config
            || origin != value.origin
            || !projects.contains(&value.project_id)
            || !workspaces
                .get(&value.id)
                .is_some_and(|id| projects.contains(id))
            || !branches
                .get(&value.selected_branch_id)
                .is_some_and(|branch| branch.session_id == value.id)
        {
            return Err(db("base session data or selected branch is inconsistent"));
        }
        let root = sessions
            .get(&value.root_id)
            .ok_or_else(|| db("missing session root"))?;
        if root.parent_id.is_some() || root.root_id != root.id {
            return Err(db("invalid session root"));
        }
        let mut current = Some(value.id);
        let mut visited = HashSet::new();
        while let Some(id) = current {
            let parent = sessions
                .get(&id)
                .ok_or_else(|| db("missing session parent"))?;
            if !visited.insert(id) || parent.root_id != value.root_id {
                return Err(db("inconsistent session ancestry"));
            }
            if parent.parent_id.is_none() && parent.id != root.id {
                return Err(db("session ancestry does not reach its root"));
            }
            current = parent.parent_id;
        }
        // Copy origin is historical provenance: its source may legitimately be deleted.
    }
    if branches
        .values()
        .any(|branch| !sessions.contains_key(&branch.session_id))
    {
        return Err(db("branch has no session"));
    }
    Ok(())
}

pub(crate) fn write(tx: &Transaction<'_>, facts: &Foundation) -> Result<()> {
    for row in &facts.projects {
        tx.execute(
            "INSERT INTO projects(id,directory,name,archived,sort_order) VALUES(?1,?2,?3,?4,?5)",
            params![
                row.project.id.to_string(),
                row.project
                    .directory
                    .to_str()
                    .ok_or_else(|| db("non-UTF-8 project path"))?,
                row.project.name,
                row.project.archived,
                row.sort_order
            ],
        )
        .map_err(db)?;
    }
    for (key, value) in &facts.preferences {
        tx.execute(
            "INSERT INTO preferences(key,value) VALUES(?1,?2)",
            params![key, value],
        )
        .map_err(db)?;
    }
    let json: HashMap<_, _> = facts
        .session_json
        .iter()
        .map(|row| (row.session_id, row))
        .collect();
    for value in &facts.sessions {
        let raw = json
            .get(&value.id)
            .ok_or_else(|| db("missing original session JSON"))?;
        tx.execute("INSERT INTO sessions(id,project_id,parent_id,root_id,selected_branch_id,name,title,config,archived,revision,origin,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",params![value.id.to_string(),value.project_id.to_string(),value.parent_id.map(|id| id.to_string()),value.root_id.to_string(),value.selected_branch_id.to_string(),value.name,value.title,raw.config,value.archived,integer(value.revision)?,raw.origin,value.created_at,value.updated_at]).map_err(db)?;
    }
    for (session, project) in &facts.workspaces {
        tx.execute(
            "INSERT INTO session_workspaces(session_id,project_id) VALUES(?1,?2)",
            params![session.to_string(), project.to_string()],
        )
        .map_err(db)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fixture(
    branches: &[TurnBranch],
    extra_sessions: impl IntoIterator<Item = SessionId>,
) -> Foundation {
    use ash_core::{BranchId, ModelId};
    let project_id = ProjectId::new();
    let ids: std::collections::BTreeSet<_> = branches
        .iter()
        .map(|branch| branch.session_id)
        .chain(extra_sessions)
        .collect();
    let sessions: Vec<_> = ids
        .into_iter()
        .map(|id| Session {
            id,
            project_id,
            parent_id: None,
            root_id: id,
            selected_branch_id: branches
                .iter()
                .find(|branch| branch.session_id == id)
                .map(|branch| branch.id)
                .unwrap_or_else(BranchId::new),
            name: "target fixture".into(),
            title: None,
            config: ash_agent::AgentConfig::new(ModelId::new("fixture/model"), None, None),
            archived: false,
            revision: 0,
            origin: None,
            created_at: "created".into(),
            updated_at: "updated".into(),
        })
        .collect();
    Foundation {
        projects: vec![ProjectRecord {
            project: Project {
                id: project_id,
                directory: "/fixture".into(),
                name: None,
                archived: false,
            },
            sort_order: 0,
        }],
        session_json: sessions
            .iter()
            .map(|session| SessionJson {
                session_id: session.id,
                config: serde_json::to_string(&session.config).unwrap(),
                origin: None,
            })
            .collect(),
        workspaces: sessions
            .iter()
            .map(|session| (session.id, project_id))
            .collect(),
        sessions,
        preferences: vec![],
    }
}
