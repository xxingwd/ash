//! Root-owned Goal facts. Reading or changing a Goal never grants execution permission.
use crate::{
    app::write_budget,
    runtime::Queued,
    storage::{Result, Store},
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

#[derive(Serialize)]
#[serde(transparent)]
pub(crate) struct ValidatedGoalAction(GoalAction);

impl ValidatedGoalAction {
    pub(crate) fn as_action(&self) -> &GoalAction {
        &self.0
    }

    pub(crate) fn into_action(self) -> GoalAction {
        self.0
    }
}

impl GoalAction {
    pub(crate) fn validate(self) -> Result<ValidatedGoalAction> {
        Ok(ValidatedGoalAction(match self {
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
        }))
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

fn goal_output(record: &GoalRecord) -> Result<ToolOutput> {
    serde_json::to_string(record)
        .map(ToolOutput::from)
        .map_err(|error| AshError::Config(error.into()))
}

impl App {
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
        self.ensure_open()?;
        let permit = self.write_budget(weight)?;
        self.store
            .write_goal(session, expected_revision, action, None, permit)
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
    store: Store,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    session: SessionId,
    root: bool,
}
impl Goals {
    pub(crate) fn new(
        store: Store,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        session: &Session,
    ) -> Self {
        Self {
            store,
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
        let text = if self.root {
            let record = tokio::select! {
                biased;
                () = context.cancellation.cancelled() => return Err(AshError::Cancelled),
                record = self.store.read_goal(self.session) => record?,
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
                        store: self.store.clone(),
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
    store: Store,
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
        if !self.update {
            let _: ReadArgs = serde_json::from_value(value)
                .map_err(|error| ToolError::Execution(error.to_string()))?;
            let record = self
                .store
                .read_tool_goal(context)
                .await
                .map_err(|error| ToolError::Execution(error.to_string()))?;
            return goal_output(&record).map_err(|error| ToolError::Execution(error.to_string()));
        }
        let _sender = self
            .sender
            .upgrade()
            .ok_or_else(|| ToolError::Execution("host is closed".into()))?;
        let weight = serde_json::to_vec(&value)
            .map_err(|error| ToolError::Execution(error.to_string()))?
            .len();
        let args: UpdateArgs = serde_json::from_value(value)
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let permit = write_budget(&self.bytes, weight)
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let record = self
            .store
            .write_tool_goal(context, args.expected_revision, args.action, permit)
            .await
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        goal_output(&record).map_err(|error| ToolError::Execution(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_action_serializes_normalized_content_for_admission() {
        let action = GoalAction::Create {
            content: "  task  ".into(),
        }
        .validate()
        .unwrap();
        assert_eq!(
            serde_json::to_vec(&action).unwrap(),
            br#"{"kind":"create","content":"task"}"#
        );
    }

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

    #[tokio::test]
    async fn tool_schemas_come_from_the_typed_actions_and_have_no_target_or_caller_properties() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).await.unwrap();
        let (sender, _) = mpsc::channel(1);
        let tool = |update| GoalTool {
            store: store.clone(),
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
