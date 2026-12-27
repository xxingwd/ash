//! Execution-scoped project capability. Project membership grants no authority
//! over existing conversations. Each new root has one durable creation receipt.
use super::{
    commit_staged, configured_root, db, get_session, id, query, session,
    session_access::{self, scope},
    workspaces, Result,
};
use crate::{
    host_tools::{tool_error, Binding},
    session::SessionOwner,
    worktree::{GitBranch, PreparedBranch, Worktrees},
};
use ash_core::{
    AppError, AshError, Input, InputMode, ItemId, ProjectId, SessionId, ToolContext, ToolError,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use uuid::Uuid;

/// Project operations available to an installed Bot plugin. Each tool call
/// revalidates the execution and the operator's current project grants.
#[derive(Clone)]
pub struct Projects {
    host: Binding,
    plugin: &'static str,
    worktrees: Option<Worktrees>,
}

const GRANTED: &str = " FROM bot_allowed_projects a JOIN projects p ON p.id=a.project_id
    WHERE a.bot_id=?1 AND NOT p.archived AND NOT EXISTS(SELECT 1 FROM bot_workspaces b WHERE b.project_id=p.id)";

#[derive(Serialize)]
pub struct GrantedProject {
    pub project_id: ProjectId,
    pub name: Option<String>,
}
#[derive(Serialize)]
pub struct ProjectAgent {
    pub agent_id: SessionId,
    pub name: String,
    pub status: String,
    pub queued: u32,
}
#[derive(Serialize)]
pub struct ProjectSubmission {
    pub agent_id: SessionId,
    pub input_id: ItemId,
}

enum Target<B> {
    New {
        project: ProjectId,
        name: String,
        branch: B,
    },
    Existing(SessionId),
}

impl Projects {
    pub(crate) fn new(host: Binding, plugin: &'static str, worktrees: Option<Worktrees>) -> Self {
        Self {
            host,
            plugin,
            worktrees,
        }
    }

    fn authorize(&self, c: &Connection, project: ProjectId) -> Result<()> {
        let granted: bool = c
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 {GRANTED} AND p.id=?2)"),
                [self.host.root.to_string(), project.to_string()],
                |r| r.get(0),
            )
            .map_err(db)?;
        if !granted {
            return Err(AppError::Forbidden.into());
        }
        Ok(())
    }

    pub async fn list(
        &self,
        ctx: ToolContext,
    ) -> std::result::Result<Vec<GrantedProject>, ToolError> {
        self.host.check(&ctx)?;
        let host = self.host.clone();
        self.host
            .store
            .read(move |c| {
                host.caller(c)?;
                query(
                    c,
                    &format!("SELECT p.id,p.name {GRANTED} ORDER BY p.sort_order,p.id"),
                    [host.root.to_string()],
                    |r| {
                        Ok(GrantedProject {
                            project_id: id(r, "id")?,
                            name: r.get("name")?,
                        })
                    },
                )
            })
            .await
            .map_err(tool_error)
    }

    pub async fn agents(
        &self,
        ctx: ToolContext,
        project: ProjectId,
    ) -> std::result::Result<Vec<ProjectAgent>, ToolError> {
        const AGENTS: &str = "SELECT s.id,s.name,s.execution_id IS NOT NULL AS running,s.dispatch_state,
                (SELECT count(*) FROM queue q WHERE q.session_id=s.id AND q.branch_id=s.selected_branch_id) AS queued
                FROM project_agent_links l JOIN sessions s ON s.id=l.agent_id
                WHERE l.creator_id=?1 AND l.plugin=?2 AND s.project_id=?3 AND NOT s.archived ORDER BY s.created_at,s.id";
        self.host.check(&ctx)?;
        let access = self.clone();
        self.host
            .store
            .read(move |c| {
                access.host.caller(c)?;
                access.authorize(c, project)?;
                query(
                    c,
                    AGENTS,
                    params![
                        access.host.root.to_string(),
                        access.plugin,
                        project.to_string()
                    ],
                    |r| {
                        let queued = r.get::<_, u32>("queued")?;
                        let dispatch: String = r.get("dispatch_state")?;
                        let status = if r.get::<_, bool>("running")? {
                            "running".to_owned()
                        } else if dispatch == "queued" && queued == 0 {
                            "idle".to_owned()
                        } else {
                            dispatch
                        };
                        Ok(ProjectAgent {
                            agent_id: id(r, "id")?,
                            name: r.get("name")?,
                            status,
                            queued,
                        })
                    },
                )
            })
            .await
            .map_err(tool_error)
    }

    pub async fn create(
        &self,
        ctx: ToolContext,
        project: ProjectId,
        name: String,
        task: String,
        branch: GitBranch,
    ) -> std::result::Result<ProjectSubmission, ToolError> {
        let name = name.trim();
        if name.is_empty() || name.len() > 120 || name.chars().any(char::is_control) {
            return Err(ToolError::Execution(
                "Expected a short, nonempty agent name".into(),
            ));
        }
        self.submit(
            ctx,
            Target::New {
                project,
                name: name.to_owned(),
                branch,
            },
            task,
        )
        .await
    }

    pub async fn assign(
        &self,
        ctx: ToolContext,
        agent: SessionId,
        message: String,
    ) -> std::result::Result<ProjectSubmission, ToolError> {
        self.submit(ctx, Target::Existing(agent), message).await
    }

    async fn submit(
        &self,
        ctx: ToolContext,
        target: Target<GitBranch>,
        message: String,
    ) -> std::result::Result<ProjectSubmission, ToolError> {
        let call = self.host.check(&ctx)?;
        if message.trim().is_empty() {
            return Err(ToolError::Execution("Expected a nonempty task".into()));
        }
        let input = Input::user(message);
        session::validate_user_input(&input).map_err(tool_error)?;
        let permit = crate::app::write_budget(&self.host.endpoint.bytes, input.byte_len())
            .map_err(tool_error)?;
        let (agent, target) = match target {
            Target::New {
                project,
                name,
                branch,
            } => {
                let agent = SessionId::from(Uuid::new_v5(&call, b"project-root"));
                let access = self.clone();
                let branch = self
                    .host
                    .store
                    .prepare_branch(agent, project, branch, self.worktrees.as_ref(), move |c| {
                        access.host.caller(c)?;
                        let source = access.host.source;
                        session::require_consumed_source(c, source.scope, source.item)?;
                        access.authorize(c, project)
                    })
                    .await
                    .map_err(tool_error)?;
                (
                    agent,
                    Target::New {
                        project,
                        name,
                        branch,
                    },
                )
            }
            Target::Existing(id) => (id, Target::Existing(id)),
        };
        let item = ItemId::from(Uuid::new_v5(&call, b"project-input"));
        let access = self.clone();
        self.host
            .store
            .writer_call(move |c, writer| {
                let _permit = permit;
                let receipt = ProjectSubmission {
                    agent_id: agent,
                    input_id: item,
                };
                access.commit(c, writer, &ctx, target, &receipt, input)?;
                Ok(receipt)
            })
            .await
            .map_err(tool_error)
    }

    fn commit(
        &self,
        c: &mut Connection,
        writer: &mut super::writer::Writer,
        ctx: &ToolContext,
        target: Target<PreparedBranch>,
        receipt: &ProjectSubmission,
        input: Input,
    ) -> Result<()> {
        let ProjectSubmission {
            agent_id: agent,
            input_id: item,
        } = *receipt;
        let host = &self.host;
        let flags = host.store.control.read();
        let (owners, catalog) = writer.sessions_and_catalog()?;
        let tx = c.transaction().map_err(db)?;
        let caller = host.caller(&tx)?;
        if flags.shutdown || flags.is_stopping(&caller) || ctx.cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        let source = host.source;
        session::require_consumed_source(&tx, source.scope, source.item)?;
        owners.load(&tx, source.scope)?.publication.check_valid()?;
        let reports = owners.project_reports.contains(&self.plugin);
        let register = |tx: &rusqlite::Transaction<'_>| -> Result<()> {
            if reports {
                tx.execute(
                    "INSERT INTO project_reports(input_id,agent_id,bot_branch) VALUES(?1,?2,?3)",
                    params![
                        item.to_string(),
                        agent.to_string(),
                        source.scope.branch_id.to_string()
                    ],
                )
                .map_err(db)?;
            }
            Ok(())
        };
        let link=tx.query_row("SELECT initial_name FROM project_agent_links WHERE creator_id=?1 AND plugin=?2 AND agent_id=?3",params![caller.id.to_string(),self.plugin,agent.to_string()],|row|row.get::<_,String>(0)).optional().map_err(db)?;
        if let Target::New {
            project,
            name,
            branch,
        } = &target
        {
            self.authorize(&tx, *project)?;
            if link.is_none() {
                catalog.check_valid()?;
                super::ensure_session_id_available(&tx, agent)?;
                let model =
                    super::collaboration::child_model(&tx, caller.id)?.unwrap_or_else(|| {
                        host.child_models
                            .as_ref()
                            .map(|m| ash_core::ModelId::new(m.read().selected.clone()))
                            .unwrap_or_else(|| caller.config.model.clone())
                    });
                let config = ash_agent::AgentConfig::new(
                    model,
                    Some(ash_agent::Profile::builtin("default")?),
                    None,
                );
                let mut root = configured_root(agent, *project, config);
                root.name = name.clone();
                root.title = Some(name.clone());
                let target = scope(&root);
                session_access::insert_root(&tx, &root)?;
                workspaces::install_branch(&tx, agent, *project, branch)?;
                tx.execute("INSERT INTO project_agent_links(agent_id,creator_id,plugin,initial_name) VALUES(?1,?2,?3,?4)",params![agent.to_string(),caller.id.to_string(),self.plugin,name]).map_err(db)?;
                session::enqueue_agent(&tx, target, item, &input, source.scope, source.item)?;
                register(&tx)?;
                let owner = SessionOwner::boot_in(&tx, target, true)?;
                let row = session::summary::stored(&tx, agent)?;
                commit_staged(tx, Ok(())).inspect_err(|e| {
                    if matches!(e, AshError::App(AppError::OutcomeUnknown)) {
                        catalog.invalidate();
                    }
                })?;
                owners.publish_root(catalog, owner, row);
                host.store.input_changes.ready.notify_one();
                return Ok(());
            }
        }
        let initial_name = link.ok_or(AppError::Forbidden)?;
        let receiver = get_session(&tx, agent)?;
        if receiver.archived || !session_access::ordinary_root(&tx, &receiver)? {
            return Err(AppError::Forbidden.into());
        }
        match &target {
            Target::New {
                project,
                name,
                branch,
            } => {
                if receiver.project_id != *project || *name != initial_name {
                    return Err(AppError::Conflict.into());
                }
                workspaces::check_branch(&tx, agent, branch)?;
            }
            Target::Existing(_) => self.authorize(&tx, receiver.project_id)?,
        }
        let dest = scope(&receiver);
        if session::replay_agent(
            &tx,
            dest,
            item,
            &input,
            source.scope,
            source.item,
            InputMode::Followup,
        )? {
            return super::transaction::rollback(tx, Ok(()));
        }
        if matches!(target, Target::New { .. }) {
            return Err(AppError::Conflict.into());
        }
        if flags.is_stopping(&receiver) {
            return Err(AppError::Busy.into());
        }
        let owner = owners.load(&tx, dest)?;
        let (publication, wake) =
            owner.stage_agent_message(&tx, dest, item, &input, source, InputMode::Followup)?;
        register(&tx)?;
        commit_staged(tx, Ok(())).inspect_err(|e| {
            if matches!(e, AshError::App(AppError::OutcomeUnknown)) {
                owner.publication.invalidate();
            }
        })?;
        owner.publication.publish(publication);
        if wake {
            host.store.input_changes.ready.notify_one();
        }
        Ok(())
    }
}

/// Resolve only an execution claimed from a registered assignment. Writer
/// serialization keeps this check adjacent to the terminal write.
pub(super) fn report_target(
    c: &Connection,
    agent: SessionId,
    plugins: &[&str],
) -> Result<Option<(crate::session_publication::BranchScope, ItemId)>> {
    if plugins.is_empty() {
        return Ok(None);
    }
    let row = c
        .query_row(
            "SELECT l.plugin,l.creator_id,r.bot_branch,r.input_id
         FROM sessions s JOIN project_reports r ON r.execution_id=s.execution_id AND r.agent_id=s.id
         JOIN project_agent_links l ON l.agent_id=s.id
         JOIN bot_allowed_projects a ON a.bot_id=l.creator_id AND a.project_id=s.project_id
         JOIN projects p ON p.id=a.project_id AND NOT p.archived
         JOIN bots b ON b.session_id=l.creator_id AND b.enabled
         JOIN sessions dest ON dest.id=b.session_id AND dest.selected_branch_id=r.bot_branch
         JOIN projects home ON home.id=dest.project_id AND NOT home.archived
         WHERE s.id=?1 AND NOT s.archived AND NOT dest.archived AND dest.dispatch_state<>'paused'",
            [agent.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>("plugin")?,
                    crate::session_publication::BranchScope {
                        session_id: id(row, "creator_id")?,
                        branch_id: id(row, "bot_branch")?,
                    },
                    id(row, "input_id")?,
                ))
            },
        )
        .optional()
        .map_err(db)?;
    Ok(row.and_then(|(plugin, scope, input)| {
        plugins.contains(&plugin.as_str()).then_some((scope, input))
    }))
}
