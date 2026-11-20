//! Root-owned Goal facts. Reading or changing a Goal never grants execution permission.
use crate::{
    app::request,
    runtime::{Command, Queued, Reply, Runtime},
    storage::Result,
    App, Session,
};
use ash_core::{
    AppError, AshError, ContextUpdate, Extension, PrepareContext, PrepareOutput, Reference,
    SessionId, Tool, ToolContext, ToolContribution, ToolError, ToolOutput, ToolPolicy, ToolTimeout,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

// Every accepted record must fit a complete, untruncated tool response.
pub(crate) const GOAL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalRecord<R = Reference> {
    pub session_id: SessionId,
    pub revision: u64,
    pub goal: Option<Goal<R>>,
    pub updated_by: Option<R>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Goal<R = Reference> {
    pub content: String,
    pub progress: String,
    pub state: GoalState<R>,
}

/// Completed is an attributed claim with references, not independently verified success.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalState<R = Reference> {
    Paused,
    Active,
    Blocked { reason: String },
    Completed { claim: String, evidence: Vec<R> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalAction {
    Create {
        content: String,
    },
    Edit {
        content: String,
    },
    Progress {
        progress: String,
    },
    Pause {},
    Activate {},
    Block {
        reason: String,
    },
    Complete {
        claim: String,
        evidence: Vec<Reference>,
    },
    Clear {},
}

fn text(value: String, limit: usize, required: bool) -> Result<String> {
    if value.len() > limit {
        return Err(AppError::PayloadTooLarge.into());
    }
    let value = value.trim().to_owned();
    if required && value.is_empty() {
        return Err(AshError::Config("Goal text must not be empty".into()));
    }
    Ok(value)
}

impl GoalAction {
    pub(crate) fn validate(self) -> Result<Self> {
        Ok(match self {
            Self::Create { content } => Self::Create {
                content: text(content, 16 * 1024, true)?,
            },
            Self::Edit { content } => Self::Edit {
                content: text(content, 16 * 1024, true)?,
            },
            Self::Progress { progress } => Self::Progress {
                progress: text(progress, 4 * 1024, false)?,
            },
            Self::Block { reason } => Self::Block {
                reason: text(reason, 4 * 1024, true)?,
            },
            Self::Complete { claim, evidence } => {
                if evidence.len() > 16 {
                    return Err(AppError::PayloadTooLarge.into());
                }
                Self::Complete {
                    claim: text(claim, 4 * 1024, true)?,
                    evidence,
                }
            }
            action => action,
        })
    }

    pub(crate) fn apply(self, current: Option<Goal>) -> Result<Option<Goal>> {
        match (self, current) {
            (Self::Create { content }, None) => Ok(Some(Goal {
                content,
                progress: String::new(),
                state: GoalState::Paused,
            })),
            (Self::Create { .. }, Some(_)) | (_, None) => Err(AppError::Conflict.into()),
            (Self::Clear {}, Some(_)) => Ok(None),
            (action, Some(mut goal)) => {
                match action {
                    Self::Edit { content } => {
                        if goal.content != content {
                            goal.content = content;
                            goal.progress.clear();
                            goal.state = GoalState::Paused;
                        }
                    }
                    Self::Progress { progress } => goal.progress = progress,
                    Self::Pause {} => goal.state = GoalState::Paused,
                    Self::Activate {} => goal.state = GoalState::Active,
                    Self::Block { reason } => goal.state = GoalState::Blocked { reason },
                    Self::Complete { claim, evidence } => {
                        goal.state = GoalState::Completed { claim, evidence }
                    }
                    Self::Create { .. } | Self::Clear {} => unreachable!("handled above"),
                }
                Ok(Some(goal))
            }
        }
    }
}

pub(crate) enum GoalCommand {
    Read(SessionId, Reply<GoalRecord>),
    Update(SessionId, u64, GoalAction, Reply<GoalRecord>),
    Tool {
        context: ToolContext,
        update: bool,
        value: Value,
        reply: Reply<ToolOutput>,
    },
}

impl GoalCommand {
    pub(crate) async fn process(self, rt: &mut Runtime) {
        match self {
            Self::Read(session, reply) => {
                let _ = reply.send(rt.store.goal(session).await);
            }
            Self::Update(session, revision, action, reply) => {
                let result = rt.store.update_goal(session, revision, action, None).await;
                if let Ok(record) = &result {
                    rt.goal_updated(record, None, false);
                }
                let _ = reply.send(result);
            }
            Self::Tool {
                context,
                update,
                value,
                reply,
            } => {
                let result = async {
                    rt.validate_context(&context)?;
                    let record = if update {
                        let args: UpdateArgs = serde_json::from_value(value)
                            .map_err(|error| AshError::Config(error.into()))?;
                        let progress = matches!(args.action, GoalAction::Progress { .. });
                        let record = rt
                            .store
                            .update_goal(
                                context.session_id,
                                args.expected_revision,
                                args.action,
                                Some(Reference::Invocation {
                                    target: crate::operations::invocation_ref(&context),
                                }),
                            )
                            .await?;
                        rt.goal_updated(
                            &record,
                            Some(crate::operations::invocation_ref(&context).turn_id),
                            progress,
                        );
                        record
                    } else {
                        let _: ReadArgs = serde_json::from_value(value)
                            .map_err(|error| AshError::Config(error.into()))?;
                        rt.store.goal(context.session_id).await?
                    };
                    serde_json::to_string(&record)
                        .map(ToolOutput::from)
                        .map_err(|error| AshError::Config(error.into()))
                }
                .await;
                let _ = reply.send(result);
            }
        }
    }
}

impl App {
    pub async fn goal(&self, session: SessionId) -> Result<GoalRecord> {
        self.call(false, 0, |reply| {
            Command::Goal(Box::new(GoalCommand::Read(session, reply)))
        })
        .await
    }

    /// Compare-and-set Goal facts only. Active never resumes or queues an Agent.
    pub async fn update_goal(
        &self,
        session: SessionId,
        expected_revision: u64,
        action: GoalAction,
    ) -> Result<GoalRecord> {
        let action = action.validate()?;
        let weight = serde_json::to_vec(&action)
            .map_err(|error| AshError::Config(error.into()))?
            .len();
        self.call(false, weight, |reply| {
            Command::Goal(Box::new(GoalCommand::Update(
                session,
                expected_revision,
                action,
                reply,
            )))
        })
        .await
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    expected_revision: u64,
    action: GoalAction,
}

pub(crate) struct Goals {
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    session: SessionId,
    root: bool,
}
impl Goals {
    pub(crate) fn new(
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        session: &Session,
    ) -> Self {
        Self {
            sender,
            bytes,
            session: session.id,
            root: session.parent_id.is_none(),
        }
    }
}
#[async_trait::async_trait]
impl Extension for Goals {
    fn id(&self) -> &str {
        "goal"
    }
    fn tool_names(&self) -> &[&str] {
        &["read_goal", "update_goal"]
    }

    async fn prepare(&self, context: &PrepareContext<'_>) -> Result<PrepareOutput> {
        let sender = self.sender.upgrade().ok_or(AppError::StorageUnavailable)?;
        let text = if self.root {
            let record = tokio::select! {
                biased;
                () = context.cancellation.cancelled() => return Err(AshError::Cancelled),
                record = request(&sender, &self.bytes, 0, |reply| Command::Goal(Box::new(GoalCommand::Read(self.session, reply)))) => record?,
            };
            if record.goal.is_some() {
                Some(format!("Goal facts only; Active is not scheduling authority. Completed is an attributed, unverified claim, not a verified result.\n{}", serde_json::to_string(&record).map_err(|error| AshError::Config(error.into()))?))
            } else {
                None
            }
        } else {
            None
        };
        let tools = if self.root {
            [false, true]
                .into_iter()
                .map(|update| {
                    Arc::new(GoalTool {
                        sender: self.sender.clone(),
                        bytes: self.bytes.clone(),
                        update,
                    }) as Arc<dyn Tool>
                })
                .collect()
        } else {
            vec![]
        };
        Ok(PrepareOutput {
            sections: vec![ContextUpdate::Section {
                source: "goal".into(),
                key: "current".into(),
                text,
            }],
            tools: Some(ToolContribution {
                tools,
                policy: ToolPolicy::Selected,
            }),
        })
    }

    async fn before_tools(&self, context: &PrepareContext<'_>) -> Result<Option<PrepareOutput>> {
        self.prepare(context).await.map(Some)
    }
}

struct GoalTool {
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    update: bool,
}
#[async_trait::async_trait]
impl Tool for GoalTool {
    fn name(&self) -> &str {
        if self.update {
            "update_goal"
        } else {
            "read_goal"
        }
    }
    fn description(&self) -> &str {
        if self.update {
            "Compare-and-set this root Agent's Goal facts. Read the latest revision first. Create starts Paused; Active grants no execution. Completed is a source-attributed claim, not verified success. Cite confirmed Turn/Item evidence or exact slices/selections; Invocation provenance is not completion evidence. No task is queued or resumed."
        } else {
            "Read this root Agent's Goal and revision. This never starts work. A missing or cleared Goal is None; clearing retains its revision to prevent stale writes."
        }
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Disabled
    }
    fn acquires_tool_permit(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        let mut generator = schemars::generate::SchemaSettings::default()
            .with(|settings| {
                settings.inline_subschemas = true;
                settings.meta_schema = None;
            })
            .into_generator();
        if self.update {
            generator.root_schema_for::<UpdateArgs>().to_value()
        } else {
            generator.root_schema_for::<ReadArgs>().to_value()
        }
    }
    async fn execute(
        &self,
        context: ToolContext,
        value: Value,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| ToolError::Execution("host is closed".into()))?;
        let weight = serde_json::to_vec(&value)
            .map_err(|error| ToolError::Execution(error.to_string()))?
            .len();
        request(&sender, &self.bytes, weight, |reply| {
            Command::Goal(Box::new(GoalCommand::Tool {
                context,
                update: self.update,
                value,
                reply,
            }))
        })
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_arguments_reject_target_and_caller_fields_instead_of_accepting_model_authority() {
        for value in [
            serde_json::json!({"session_id":SessionId::new()}),
            serde_json::json!({"caller":SessionId::new()}),
        ] {
            assert!(serde_json::from_value::<ReadArgs>(value.clone()).is_err());
            let mut update = serde_json::json!({"expected_revision":0,"action":{"kind":"create","content":"task"}});
            update
                .as_object_mut()
                .unwrap()
                .extend(value.as_object().unwrap().clone());
            assert!(serde_json::from_value::<UpdateArgs>(update).is_err());
        }
        assert!(serde_json::from_value::<UpdateArgs>(
            serde_json::json!({"expected_revision":0,"action":{"kind":"activate","verified":true}})
        )
        .is_err());
        assert!(serde_json::from_value::<ReadArgs>(serde_json::json!({})).is_ok());
        assert!(serde_json::from_value::<UpdateArgs>(
            serde_json::json!({"expected_revision":0,"action":{"kind":"create","content":"task"}})
        )
        .is_ok());
    }

    #[test]
    fn tool_schemas_come_from_the_typed_actions_and_have_no_target_or_caller_properties() {
        let (sender, _) = mpsc::channel(1);
        let tool = |update| GoalTool {
            sender: sender.downgrade(),
            bytes: Arc::new(Semaphore::new(1)),
            update,
        };
        let read = tool(false).parameters_schema();
        assert_eq!(read["type"], "object");
        assert_eq!(read["additionalProperties"], false);
        let update = tool(true).parameters_schema();
        let properties = update["properties"].as_object().unwrap();
        assert_eq!(
            properties.keys().map(String::as_str).collect::<Vec<_>>(),
            ["action", "expected_revision"]
        );
        assert_eq!(update["additionalProperties"], false);
        assert!(update.get("$defs").is_none());
        assert!(update.get("$schema").is_none());
        assert_eq!(tool(true).timeout(), ToolTimeout::Disabled);
        assert!(!tool(true).acquires_tool_permit());
    }
}
