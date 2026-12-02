//! Advisory tool projections from one committed snapshot, not dispatch authority.
use super::*;
use ash_core::{ToolContext, ToolOutput, TurnHead, TurnId, TurnResult};
use std::path::PathBuf;

pub(crate) enum CollaborationQuery {
    Agents,
    Workspaces,
    WorkspaceAgents(ProjectId),
}

impl Store {
    pub(crate) async fn read_collaboration_tool(
        &self,
        context: ToolContext,
        query: CollaborationQuery,
    ) -> Result<ToolOutput> {
        self.read_tool_snapshot(context, move |db, caller, stopping| {
            let output = match query {
                CollaborationQuery::Agents => {
                    serde_json::to_string(&agents(db, &caller, &stopping)?)
                }
                CollaborationQuery::Workspaces => {
                    serde_json::to_string(&list_workspaces(db, &caller)?)
                }
                CollaborationQuery::WorkspaceAgents(workspace) => {
                    serde_json::to_string(&workspace_agents(db, &caller, workspace)?)
                }
            };
            output
                .map(Into::into)
                .map_err(|error| AshError::Config(error.into()))
        })
        .await
    }
}

#[derive(Serialize)]
struct AgentEntry {
    id: SessionId,
    name: String,
    relation: Relation,
    status: Status,
    queued: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Relation {
    #[serde(rename = "self")]
    Current,
    Parent,
    Child,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Stopping,
    Running,
    Paused,
    Queued,
    Idle,
}

fn agents(db: &Connection, caller: &Session, stopping: &LiveControl) -> Result<Vec<AgentEntry>> {
    let members = query(
        db,
        "SELECT * FROM sessions WHERE root_id=?1 AND (id=?2 OR id=?3 OR parent_id=?2) ORDER BY id",
        params![
            caller.root_id.to_string(),
            caller.id.to_string(),
            caller.parent_id.map(|id| id.to_string())
        ],
        session,
    )?;
    members
        .into_iter()
        .map(|member| {
            let relation = if member.id == caller.id {
                Relation::Current
            } else if caller.parent_id == Some(member.id) {
                Relation::Parent
            } else {
                Relation::Child
            };
            let queued = queued_count(db, member.id)?;
            let status = agent_status(db, &member, stopping, queued)?;
            Ok(AgentEntry {
                id: member.id,
                name: member.name,
                relation,
                status,
                queued,
            })
        })
        .collect()
}

fn agent_status(
    db: &Connection,
    member: &Session,
    stopping: &LiveControl,
    queued: usize,
) -> Result<Status> {
    if stopping.is_stopping(member) {
        return Ok(Status::Stopping);
    }
    let branch = transactions::get_branch(db, member.selected_branch_id)?;
    if matches!(branch.head, Some(TurnHead::Running { .. })) {
        return Ok(Status::Running);
    }
    let dispatch = dispatch::state(db, member.id)?;
    if dispatch.is_paused() || bots::bot_enabled(db, member.id)? == Some(false) {
        return Ok(Status::Paused);
    }
    if queued > 0 && startable_input_in(db, member.selected_branch_id)? {
        return Ok(if dispatch.is_enabled() {
            Status::Queued
        } else {
            Status::Paused
        });
    }
    Ok(Status::Idle)
}

fn workspace_visibility(db: &Connection, caller: &Session) -> Result<(ProjectId, Vec<ProjectId>)> {
    let current = workspaces::project_in(db, caller.id)?;
    let mut ids = vec![current];
    if caller.parent_id.is_none() && bots::bot_enabled(db, caller.id)?.is_some() {
        ids.extend(
            bots::allowed_projects(db, caller.id)?
                .into_iter()
                .filter(|id| *id != current),
        );
    }
    Ok((current, ids))
}

#[derive(Serialize)]
struct WorkspaceEntry {
    id: ProjectId,
    name: Option<String>,
    directory: PathBuf,
    current: bool,
    #[serde(rename = "self")]
    own: bool,
    archived: bool,
    new_work: bool,
}

fn list_workspaces(db: &Connection, caller: &Session) -> Result<Vec<WorkspaceEntry>> {
    let (current, ids) = workspace_visibility(db, caller)?;
    ids.into_iter()
        .map(|id| {
            let project = get_project(db, id)?;
            Ok(WorkspaceEntry {
                id,
                name: project.name,
                directory: project.directory,
                current: id == current,
                own: id == current,
                archived: project.archived,
                new_work: bots::workspace_allowed(db, caller.root_id, id)?,
            })
        })
        .collect()
}

#[derive(Serialize)]
struct WorkspaceAgent {
    id: SessionId,
    name: String,
    title: Option<String>,
    root_id: SessionId,
    parent_id: Option<SessionId>,
    workspace_id: ProjectId,
    active_turn_id: Option<TurnId>,
    queued: usize,
    last_result: Option<TurnResult>,
    controllable: bool,
    can_start_work: bool,
}

fn workspace_agents(
    db: &Connection,
    caller: &Session,
    workspace: ProjectId,
) -> Result<Vec<WorkspaceAgent>> {
    let (_, visible) = workspace_visibility(db, caller)?;
    if !visible.contains(&workspace) {
        return Err(AppError::Forbidden.into());
    }
    let members = query(db, "SELECT s.* FROM sessions s JOIN session_workspaces w ON w.session_id=s.id WHERE w.project_id=?1 ORDER BY s.id LIMIT 200", [workspace.to_string()], session)?;
    let workspace_allowed = bots::workspace_allowed(db, caller.root_id, workspace)?;
    members
        .into_iter()
        .map(|member| {
            let branch = transactions::get_branch(db, member.selected_branch_id)?;
            let active_turn_id = match branch.head {
                Some(TurnHead::Running { turn_id }) => Some(turn_id),
                _ => None,
            };
            let controllable = member.parent_id == Some(caller.id);
            Ok(WorkspaceAgent {
                id: member.id,
                name: member.name,
                title: member.title,
                root_id: member.root_id,
                parent_id: member.parent_id,
                workspace_id: workspace,
                active_turn_id,
                queued: queued_count(db, member.id)?,
                last_result: last_result(db, &branch)?,
                controllable,
                can_start_work: controllable && workspace_allowed,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_agents_serializes_only_collaboration_metadata() {
        let entry = AgentEntry {
            id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
            name: "reviewer".into(),
            relation: Relation::Child,
            status: Status::Paused,
            queued: 2,
        };
        insta::assert_json_snapshot!(entry, @r#"
        {
          "id": "00000000-0000-0000-0000-000000000001",
          "name": "reviewer",
          "relation": "child",
          "status": "paused",
          "queued": 2
        }
        "#);
    }
}
