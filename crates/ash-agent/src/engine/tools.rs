use super::*;
use crate::capabilities::ToolEntry;
use ash_core::{ItemBody, ToolCallId, ToolDefinition, ToolInvoker, ToolPreview};
use serde_json::Value;
use tokio::sync::Mutex;

type Job = Result<Vec<Part>, AshError>;
pub(super) type Background = Mutex<tokio::task::JoinSet<Job>>;

impl Runner<'_> {
    pub(super) async fn collect_background(&mut self) -> Result<(), AshError> {
        while let Some(task) = self.background.get_mut().try_join_next() {
            self.commit_background(task).await?;
        }
        Ok(())
    }

    pub(super) async fn commit_background(
        &mut self,
        task: Result<Job, tokio::task::JoinError>,
    ) -> Result<(), AshError> {
        let parts = task.map_err(std::io::Error::other)??;
        if !parts.is_empty() {
            let next = self
                .state
                .clone()
                .transition(&self.agent, &self.events.route, parts)?;
            self.confirm(next).await?;
        }
        Ok(())
    }
}

impl Events {
    async fn script_message(&self, parent: PartId, input: ash_core::Input) -> Result<(), AshError> {
        input.validate()?;
        self.sender
            .send(EngineEvent::Script {
                turn_id: self.turn_id,
                parent,
                input,
            })
            .await?;
        self.script_ready.notify_one();
        Ok(())
    }
}

/// Child slots preserve publication order across parallel scripts.
pub(super) struct ToolExecutor<'a> {
    agent: &'a Agent,
    events: &'a Events,
    session_id: SessionId,
    cancellation: CancellationToken,
    usage: Usage,
    foreground: Option<&'a Background>,
    capabilities: &'a Capabilities,
    children: Mutex<Vec<Option<Part>>>,
}

impl<'a> ToolExecutor<'a> {
    pub(super) fn new(runner: &'a Runner<'a>, capabilities: &'a Capabilities) -> Self {
        Self {
            agent: &runner.agent,
            events: &runner.events,
            session_id: runner.session_id,
            cancellation: runner.cancellation.clone(),
            usage: runner.usage,
            foreground: Some(&runner.background),
            capabilities,
            children: Mutex::default(),
        }
    }

    pub(super) fn into_children(self) -> Result<Vec<Part>, AppError> {
        self.children
            .into_inner()
            .into_iter()
            .collect::<Option<_>>()
            .ok_or(AppError::Conflict)
    }

    pub(super) async fn run_model_call(&self, part: &mut Part) -> Result<(), AppError> {
        let Some(ItemBody::Tool {
            name,
            preview,
            progress: ToolProgress::Preparing { input_text },
            ..
        }) = part.body.output_mut()
        else {
            return Ok(());
        };
        let (input, entry) = match serde_json::from_str(input_text) {
            Ok(input) => (input, self.capabilities.entry(Caller::Model, name)),
            Err(err) => (
                serde_json::json!({}),
                Err(ToolError::Execution(format!(
                    "invalid tool arguments: {err}"
                ))),
            ),
        };
        **preview = entry.as_ref().map_or_else(
            |_| ToolPreview::generic(&input),
            |entry| entry.preview(&input),
        );
        self.start(part, &input).await?;
        let result = match entry {
            Ok(entry) => {
                self.run(part, entry, input, self.cancellation.clone())
                    .await
            }
            Err(err) => limit_tool_result(Err(err)),
        };
        self.finish(part, result.map_err(|err| err.to_string()))
            .await
    }

    async fn start(&self, part: &mut Part, input: &Value) -> Result<(), AppError> {
        let Some(ItemBody::Tool { progress, .. }) = part.body.output_mut() else {
            return Err(AppError::Conflict);
        };
        *progress = ToolProgress::Running {
            input: input.clone(),
        };
        if self.foreground.is_some() {
            self.events.tool(part.clone()).await;
        }
        Ok(())
    }

    async fn run(
        &self,
        part: &mut Part,
        entry: ToolEntry<'_>,
        input: Value,
        cancellation: CancellationToken,
    ) -> Result<ToolOutput, ToolError> {
        let part_id = part.id;
        tracing::debug!(phase = "tool_attempt", %part_id);
        let result = self.execute(part_id, entry, input, cancellation).await;
        tracing::debug!(phase = "tool_returned", %part_id, failed = result.is_err());
        let output = limit_tool_result(result.and_then(|output| {
            self.capabilities.validate_output(self.agent, &output)?;
            Ok(output)
        }))?;
        let Some(ItemBody::Tool { preview, .. }) = part.body.output_mut() else {
            return Err(ToolError::Execution("expected a tool item".into()));
        };
        entry.finish_preview(preview, &output);
        Ok(output)
    }

    async fn finish(
        &self,
        part: &mut Part,
        result: Result<ToolOutput, String>,
    ) -> Result<(), AppError> {
        let Some(ItemBody::Tool { progress, .. }) = part.body.output_mut() else {
            return Err(AppError::Conflict);
        };
        let ToolProgress::Running { input } = progress else {
            return Err(AppError::Conflict);
        };
        *progress = ToolProgress::Finished {
            input: input.take(),
            result,
        };
        if self.foreground.is_some() {
            self.events.tool(part.clone()).await;
        }
        Ok(())
    }

    async fn execute(
        &self,
        part_id: PartId,
        entry: ToolEntry<'_>,
        input: Value,
        cancellation: CancellationToken,
    ) -> Result<ToolOutput, ToolError> {
        let context = |timeout| ToolContext {
            session_id: self.session_id,
            turn_id: self.events.turn_id,
            part_id,
            cancellation,
            deadline: match timeout {
                ToolTimeout::Default => Some(Instant::now() + DEFAULT_TOOL_TIMEOUT),
                ToolTimeout::Disabled => None,
            },
        };
        let (tool, args) = match entry {
            ToolEntry::Tool(tool) => (tool, input),
            ToolEntry::McpCall(gateway) => gateway.resolve(input)?,
            ToolEntry::Script => return self.script(context(ToolTimeout::Default), input).await,
        };
        let context = context(tool.timeout());
        context.run(tool.execute(context.clone(), args)).await?
    }

    async fn script(&self, context: ToolContext, input: Value) -> Result<ToolOutput, ToolError> {
        let tasks = self
            .foreground
            .ok_or_else(|| ToolError::Execution("recursive exec".into()))?;
        let parent = context.part_id;
        let mut script =
            ash_code_mode::Script::start(context, input, self, self.events.script_store.clone())
                .await?;
        let result = script.next(self).await?;
        if script.has_more() {
            let agent = self.agent.clone();
            let capabilities = self.capabilities.clone();
            let events = self.events.clone();
            let session_id = self.session_id;
            let cancellation = self.cancellation.clone();
            tasks.lock().await.spawn(async move {
                let executor = ToolExecutor {
                    agent: &agent,
                    capabilities: &capabilities,
                    events: &events,
                    session_id,
                    cancellation,
                    usage: Usage::default(),
                    foreground: None,
                    children: Mutex::default(),
                };
                executor.run_background(parent, script).await
            });
        }
        Ok(result)
    }

    async fn run_background(self, parent: PartId, mut script: ash_code_mode::Script) -> Job {
        while script.has_more() {
            let result = limit_tool_result(script.next(&self).await);
            if self.cancellation.is_cancelled() {
                return Err(AshError::Cancelled);
            }
            let input = match result {
                Ok(output) => {
                    let mut input =
                        ash_core::Input::user(format!("[background completed]\n{}", output.text));
                    input.content.extend(output.attachments);
                    input
                }
                Err(err) => ash_core::Input::user(format!("[background failed] {err}")),
            };
            self.events.script_message(parent, input).await?;
        }
        Ok(self.into_children()?)
    }
}

#[async_trait::async_trait]
impl ToolInvoker for ToolExecutor<'_> {
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.capabilities.definitions(Caller::Script)
    }

    async fn notify(&self, parent: PartId, text: String) -> Result<(), ToolError> {
        self.events
            .script_message(parent, ash_core::Input::user(text))
            .await
            .map_err(|err| ToolError::Execution(err.to_string()))
    }

    async fn invoke(
        &self,
        parent: &ToolContext,
        name: &str,
        input: Value,
    ) -> Result<ToolOutput, ToolError> {
        let entry = self.capabilities.entry(Caller::Script, name)?;
        let mut part = Part::new(ItemBody::Tool {
            call_id: ToolCallId::new(),
            name: name.into(),
            preview: Box::new(entry.preview(&input)),
            progress: ToolProgress::Preparing {
                input_text: input.to_string(),
            },
        });
        part.parent_tool_id = Some(parent.part_id);
        let index = {
            let mut children = self.children.lock().await;
            if self.foreground.is_some() {
                self.events
                    .change(vec![PartChange::Put(Box::new(part.clone()))], self.usage)
                    .await;
            }
            children.push(None);
            children.len() - 1
        };
        self.start(&mut part, &input)
            .await
            .map_err(|error| ToolError::Execution(error.to_string()))?;
        let result = self
            .run(&mut part, entry, input, parent.cancellation.child_token())
            .await;
        self.finish(
            &mut part,
            result.as_ref().cloned().map_err(ToString::to_string),
        )
        .await
        .map_err(|error| ToolError::Execution(error.to_string()))?;
        self.children.lock().await[index] = Some(part);
        result
    }
}
