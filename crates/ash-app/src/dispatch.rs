//! Runtime dispatch, compaction and completion of session executions.

use super::Runtime;
use crate::{
    execution::{self, ExecutionRequest, WorkspaceContext},
    session_publication::{BranchScope, ExecutionId},
    storage::Result,
    Session,
};
use ash_core::{AppError, AshError, CancellationToken, ItemId, ModelClient, SessionId};
use rusqlite::Connection;
use std::sync::Arc;
use tokio::task::{Id, JoinError};

#[path = "compaction_execution.rs"]
mod compaction;

pub(super) struct TaskOutcome {
    scope: BranchScope,
    execution: Result<ExecutionId>,
}

pub(super) struct ActiveExecution {
    scope: BranchScope,
    root: SessionId,
    execution: ExecutionId,
    cancellation: CancellationToken,
    task: Id,
}

#[derive(Clone)]
pub(crate) struct RuntimeModel {
    pub route: Arc<str>,
    pub injected: Option<(Arc<dyn ModelClient>, usize)>,
    pub models: Arc<crate::Models>,
    pub tool: Option<Arc<dyn ash_core::Tool>>,
    pub tools: crate::HostTools,
    pub workspace_context: crate::execution::WorkspaceContext,
}

impl RuntimeModel {
    fn prepare(
        &self,
        catalog: &crate::models::SharedCatalog,
        route: &str,
    ) -> Result<(Arc<dyn ModelClient>, usize)> {
        if let Some((client, context_window)) = &self.injected {
            if route == self.route.as_ref() {
                return Ok((client.clone(), *context_window));
            }
            self.models
                .prepare(route)
                .map_err(|error| AshError::Config(error.into()))?;
            let window = self
                .models
                .context_window(route)
                .map_err(|error| AshError::Config(error.into()))?;
            return Ok((client.clone(), window));
        }
        let models = catalog.read().models.clone();
        let prepared = models
            .prepare_execution_model(route)
            .map_err(|error| AshError::Config(error.into()))?;
        Ok((prepared.client, prepared.context_window))
    }
}

struct Dispatch {
    input: ItemId,
    client: Arc<dyn ModelClient>,
    context_window: usize,
}

impl Runtime {
    pub(super) fn has_active(&self, id: SessionId) -> bool {
        self.active.contains_key(&id)
    }

    pub(super) fn execution_scopes(
        &self,
    ) -> impl Iterator<Item = (SessionId, SessionId, &CancellationToken)> {
        self.active
            .values()
            .map(|active| (active.scope.session_id, active.root, &active.cancellation))
    }

    pub(super) async fn dispatch(&mut self) -> Result<()> {
        let candidates = self
            .store
            .dispatch_candidates(self.model.route.clone())
            .await?;
        for (session, input) in candidates {
            if self.at_capacity() {
                break;
            }
            if self.has_active(session.id) || self.is_stopping(&session) {
                continue;
            }
            match self.dispatch_input(session, input).await {
                Ok(())
                | Err(AshError::App(
                    AppError::Busy
                    | AppError::Forbidden
                    | AppError::Conflict
                    | AppError::NotFound
                    | AppError::PayloadTooLarge,
                )) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn dispatch_input(&mut self, session: Session, input: ItemId) -> Result<()> {
        let (client, context_window) = match self
            .model
            .prepare(&self.catalog, session.config.model.as_str())
        {
            Ok(prepared) => prepared,
            Err(error) => {
                tracing::warn!(session = %session.id, %error, "cannot prepare session model");
                return Ok(());
            }
        };
        let dispatch = Dispatch {
            input,
            client,
            context_window,
        };
        if self.maybe_start_compaction(&session, &dispatch).await? {
            return Ok(());
        }
        let route = self.model.route.clone();
        self.start_execution(session, dispatch, move |c, session| {
            crate::storage::session_access::revalidate(c, session, &route)
        })
        .await
        .map(drop)
    }

    /// Revalidate workspace and model policy on the writer while holding
    /// the stop barrier through the claim commit.
    async fn start_execution(
        &mut self,
        session: Session,
        dispatch: Dispatch,
        authorize: impl FnOnce(&Connection, &Session) -> Result<()> + Send + 'static,
    ) -> Result<ExecutionId> {
        let scope = BranchScope {
            session_id: session.id,
            branch_id: session.selected_branch_id,
        };
        if self.has_active(session.id) || self.at_capacity() || self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        let Dispatch {
            input,
            client,
            context_window,
        } = dispatch;
        let route = session.config.model.to_string();
        let mut config = session.config.clone();
        let workspace = self.store.execution_workspace(session.id).await?;
        let bot = workspace.bot;
        if let Some(role) = workspace.parent_role {
            config.profile =
                Some(role.without_tools(&["spawn_agent", "followup_task", "interrupt_agent"]));
        }
        let ordinary = session.parent_id.is_none() && !bot;
        let tool = if ordinary {
            self.model.tool.clone()
        } else {
            None
        };
        let workspace_context = if ordinary
            || (session.parent_id.is_some()
                && matches!(self.model.workspace_context, WorkspaceContext::Configured))
        {
            self.model.workspace_context
        } else {
            WorkspaceContext::Disabled
        };
        let host_tools = if self.model.tools.enabled() {
            let model = &self.model;
            let tools = if bot {
                model.tools.without_jobs()
            } else {
                model.tools.clone()
            };
            tools
                .enabled()
                .then(|| (tools, self.resources.host_tool_endpoint()))
        } else {
            None
        };
        let configured_sources = if matches!(workspace_context, WorkspaceContext::Configured) {
            let directory = workspace.directory;
            let builtins = self.resources.has_builtin_extensions();
            let (prompt, tools) = tokio::task::spawn_blocking(move || -> Result<_> {
                let prompt = ash_agent::PromptContext::load(&directory)?;
                let tools = if builtins {
                    ash_tools::tools(directory)?
                } else {
                    Vec::new()
                };
                Ok((prompt, tools))
            })
            .await
            .map_err(|error| AshError::Config(error.into()))??;
            Some(self.resources.item_sources(
                config.profile.as_ref(),
                prompt,
                tools,
                #[cfg(target_os = "linux")]
                &self.store,
            ))
        } else {
            None
        };
        let workspace_context =
            if configured_sources.is_some() && !self.resources.has_builtin_extensions() {
                WorkspaceContext::Disabled
            } else {
                workspace_context
            };
        let control = self.store.control.clone();
        let snapshot = session.clone();
        let admitted = execution::admit(&self.store, scope, move |c, repo| {
            let flags = control.read();
            if flags.is_stopping(&snapshot) {
                return Err(AppError::Busy.into());
            }
            if snapshot.archived {
                return Err(AppError::Forbidden.into());
            }
            authorize(c, &snapshot)?;
            repo.start_execution(c, scope, input)
        })
        .await?;
        #[cfg(feature = "crash-test-fixture")]
        if std::env::var("ASH_FAULT_MODE").as_deref() == Ok("claim") {
            let ready = std::env::var_os("ASH_FAULT_READY").ok_or(AppError::Conflict)?;
            tokio::fs::write(ready, "after_claim")
                .await
                .map_err(|e| AshError::Storage(Box::new(e)))?;
            std::future::pending::<()>().await;
        }
        let execution = admitted.execution;
        let cancellation = admitted.cancellation.clone();
        // A Stop may install its barrier immediately after claim commit.
        if self.is_stopping(&session) {
            cancellation.cancel();
        }
        let request = ExecutionRequest {
            root_id: session.root_id,
            route,
            config: if bot
                && session.parent_id.is_none()
                && !self.resources.has_builtin_extensions()
            {
                ash_agent::AgentConfig::new(session.config.model, None, None)
            } else {
                config
            },
            tool,
            host_tools,
            child_models: self
                .resources
                .has_builtin_extensions()
                .then(|| self.catalog.clone()),
            workspace_context,
            configured_sources,
            context_window,
            limits: self.limits.clone(),
        };
        let store = self.store.clone();
        let task = self.tasks.spawn(async move {
            let execution = execution::run(store, client, request, admitted)
                .await
                .map(|(id, _)| id);
            TaskOutcome { scope, execution }
        });
        self.active.insert(
            session.id,
            ActiveExecution {
                scope,
                root: session.root_id,
                execution,
                cancellation,
                task: task.id(),
            },
        );
        Ok(execution)
    }

    async fn maybe_start_compaction(
        &mut self,
        session: &Session,
        dispatch: &Dispatch,
    ) -> Result<bool> {
        let input = dispatch.input;
        let scope = BranchScope {
            session_id: session.id,
            branch_id: session.selected_branch_id,
        };
        let snapshot = session.clone();
        let route = self.model.route.clone();
        let control = self.store.control.clone();
        let request = self
            .store
            .with_session(scope, move |c, owner| {
                let flags = control.read();
                if flags.is_stopping(&snapshot) {
                    return Err(AppError::Busy.into());
                }
                crate::storage::session_access::revalidate(c, &snapshot, &route)?;
                owner.start_auto_compaction(c, scope, snapshot.config.model, input)
            })
            .await?;
        if let Some(request) = request {
            self.spawn_compaction(
                dispatch.client.clone(),
                dispatch.context_window,
                session.root_id,
                request,
                None,
            );
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) async fn start_compaction(
        &mut self,
        id: SessionId,
        revision: u64,
        reply: super::Reply<()>,
    ) {
        let started = if self.has_active(id) || self.at_capacity() {
            Err(AppError::Busy.into())
        } else if self.model.tool.is_some() {
            Err(AppError::Forbidden.into())
        } else {
            let resolver = self.model.clone();
            let catalog = self.catalog.clone();
            self.store
                .edit_root(
                    id,
                    None,
                    self.model.route.clone(),
                    move |c, owner, session, stopping| {
                        if session.revision != revision {
                            return Err(AppError::Conflict.into());
                        }
                        if stopping {
                            return Err(AppError::Busy.into());
                        }
                        let scope = BranchScope {
                            session_id: id,
                            branch_id: session.selected_branch_id,
                        };
                        let (client, context_window) =
                            resolver.prepare(&catalog, session.config.model.as_str())?;
                        Ok((
                            owner.start_compaction(c, scope, session.config.model)?,
                            client,
                            context_window,
                        ))
                    },
                )
                .await
        };
        let (request, client, context_window) = match started {
            Ok(request) => request,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        self.spawn_compaction(client, context_window, id, request, Some(reply));
    }

    fn spawn_compaction(
        &mut self,
        client: Arc<dyn ModelClient>,
        context_window: usize,
        root: SessionId,
        request: crate::session::ManualCompact,
        reply: Option<super::Reply<()>>,
    ) {
        use crate::session_publication::SummaryPhase;
        let scope = request.scope;
        let execution = request.execution;
        let cancellation = request.cancellation.clone();
        if self
            .store
            .control
            .read()
            .is_stopping_scope(scope.session_id, root)
        {
            cancellation.cancel();
        }
        let task = self.tasks.spawn({
            let store = self.store.clone();
            let limits = self.limits.clone();
            async move {
                let outcome = compaction::run(
                    store,
                    client,
                    request.model.to_string(),
                    limits,
                    context_window,
                    root,
                    request,
                )
                .await;
                if let Some(reply) = reply {
                    let response = match &outcome {
                        Ok(SummaryPhase::Finished) => Ok(()),
                        Ok(SummaryPhase::Cancelled) => Err(AshError::Cancelled),
                        Ok(_) => Err(AshError::Config("Compaction failed".into())),
                        Err(AshError::App(kind)) => Err((*kind).into()),
                        Err(_) => Err(AppError::StorageUnavailable.into()),
                    };
                    let _ = reply.send(response);
                }
                TaskOutcome {
                    scope,
                    execution: outcome.map(|_| execution),
                }
            }
        });
        self.active.insert(
            scope.session_id,
            ActiveExecution {
                scope,
                root,
                execution,
                cancellation,
                task: task.id(),
            },
        );
    }

    pub(super) async fn task_completed(
        &mut self,
        result: std::result::Result<(Id, TaskOutcome), JoinError>,
    ) -> Result<()> {
        match result {
            Ok((task, TaskOutcome { scope, execution })) => {
                self.complete_execution(task, scope, execution)
            }
            Err(error) => Err(AshError::Storage(Box::new(error))),
        }
    }

    fn complete_execution(
        &mut self,
        task: Id,
        scope: BranchScope,
        execution: Result<ExecutionId>,
    ) -> Result<()> {
        let active = self
            .active
            .get(&scope.session_id)
            .ok_or(AppError::Conflict)?;
        if active.task != task || active.scope != scope || active.execution != execution? {
            return Err(AppError::Conflict.into());
        }
        // The driver only returns the ID after finish committed. Do not wake a
        // second dispatch path: scheduler policy still belongs to Runtime.
        self.active.remove(&scope.session_id);
        self.settle_pending = true;
        Ok(())
    }
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
