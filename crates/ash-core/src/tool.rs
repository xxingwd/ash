use serde::{Deserialize, Serialize};
use std::{future::Future, sync::Arc};
pub use tokio_util::sync::CancellationToken;

use crate::{error::ToolError, Content, MessageId, PartId, SessionId};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ToolTimeout {
    /// Use the agent's default timeout.
    #[default]
    Default,
    /// Run until completion or cancellation.
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters_schema: serde_json::Value,
}

#[derive(Clone)]
pub struct ToolContext {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub part_id: PartId,
    pub cancellation: CancellationToken,
    pub deadline: Option<std::time::Instant>,
}

impl ToolContext {
    /// Return the deadline supplied to a timeout-bound tool.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError`] when the tool disabled the default timeout.
    pub fn require_deadline(&self) -> Result<std::time::Instant, ToolError> {
        self.deadline.ok_or_else(|| {
            ToolError::Execution("tool requires a bounded execution deadline".to_string())
        })
    }

    /// Await one tool operation under this context's cancellation and deadline.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError::Cancelled`] or [`ToolError::DeadlineExceeded`]
    /// before the operation completes.
    pub async fn run<T>(&self, operation: impl Future<Output = T>) -> Result<T, ToolError> {
        tokio::pin!(operation);
        match self.deadline {
            Some(deadline) => tokio::select! {
                biased;
                () = self.cancellation.cancelled() => Err(ToolError::Cancelled),
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                    Err(ToolError::DeadlineExceeded)
                }
                result = &mut operation => Ok(result),
            },
            None => tokio::select! {
                biased;
                () = self.cancellation.cancelled() => Err(ToolError::Cancelled),
                result = &mut operation => Ok(result),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LoopControl {
    #[default]
    Continue,
    /// Finish this execution after confirming the tool batch. Available to
    /// extension tools even when no built-in tool currently requests it.
    Yield,
}

/// Runtime effects applied only when the tool result is confirmed. Never replayed from storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolEffect {
    SkillLoaded { name: String, tools: Vec<String> },
}

impl ToolEffect {
    fn byte_len(&self) -> usize {
        match self {
            Self::SkillLoaded { name, tools } => tools
                .iter()
                .map(|tool| std::mem::size_of::<String>().saturating_add(tool.len()))
                .fold(
                    std::mem::size_of::<Self>().saturating_add(name.len()),
                    usize::saturating_add,
                ),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<crate::LineChanges>,
    pub text: String,
    pub attachments: Vec<Content>,
    #[serde(skip)]
    pub effects: Vec<ToolEffect>,
    #[serde(skip)]
    pub control: LoopControl,
}

impl ToolOutput {
    pub fn byte_len(&self) -> usize {
        self.attachments
            .iter()
            .map(Content::byte_len)
            .chain(self.effects.iter().map(ToolEffect::byte_len))
            .fold(
                std::mem::size_of::<Self>().saturating_add(self.text.len()),
                usize::saturating_add,
            )
    }

    /// Model projection shared by all providers.
    pub fn model_input(&self) -> crate::Input {
        let mut content = vec![Content::Text(self.text.clone())];
        content.extend(self.attachments.iter().cloned());
        crate::Input { content }
    }

    pub fn with_attachments(text: impl Into<String>, attachments: Vec<Content>) -> Self {
        Self {
            text: text.into(),
            attachments,
            ..Self::default()
        }
    }
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self {
            text,
            attachments: Vec::new(),
            ..Self::default()
        }
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_string(),
            attachments: Vec::new(),
            ..Self::default()
        }
    }
}

#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn preview(&self, arguments: &serde_json::Value) -> crate::ToolPreview {
        crate::ToolPreview::generic(arguments)
    }
    fn finish_preview(&self, preview: &mut crate::ToolPreview, output: &ToolOutput) {
        preview.changes = output.changes;
    }

    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn instructions(&self) -> Option<&str> {
        None
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Default
    }
    /// Collaboration tools opt out; every other tool occupies one tool permit.
    fn acquires_tool_permit(&self) -> bool {
        true
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_string(),
            description: self.description().to_string(),
            parameters_schema: self.parameters_schema(),
        }
    }
    fn parameters_schema(&self) -> serde_json::Value;
    async fn execute(
        &self,
        ctx: ToolContext,
        args: serde_json::Value,
    ) -> std::result::Result<ToolOutput, ToolError>;
}

pub fn with_tool_instructions(
    tool: Arc<dyn Tool>,
    instructions: impl Into<String>,
) -> Arc<dyn Tool> {
    Arc::new(InstructedTool {
        tool,
        instructions: instructions.into(),
    })
}

struct InstructedTool {
    tool: Arc<dyn Tool>,
    instructions: String,
}

#[async_trait::async_trait]
impl Tool for InstructedTool {
    fn preview(&self, arguments: &serde_json::Value) -> crate::ToolPreview {
        self.tool.preview(arguments)
    }
    fn finish_preview(&self, preview: &mut crate::ToolPreview, output: &ToolOutput) {
        self.tool.finish_preview(preview, output);
    }
    fn name(&self) -> &str {
        self.tool.name()
    }

    fn description(&self) -> &str {
        self.tool.description()
    }

    fn instructions(&self) -> Option<&str> {
        Some(&self.instructions)
    }

    fn timeout(&self) -> ToolTimeout {
        self.tool.timeout()
    }

    fn acquires_tool_permit(&self) -> bool {
        self.tool.acquires_tool_permit()
    }

    fn definition(&self) -> ToolDefinition {
        self.tool.definition()
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.tool.parameters_schema()
    }

    async fn execute(
        &self,
        ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.tool.execute(ctx, args).await
    }
}

struct FnTool<Args, F, Fut, Output> {
    name: String,
    description: String,
    schema: serde_json::Value,
    timeout: ToolTimeout,
    preview: fn(&serde_json::Value) -> crate::ToolPreview,
    execute: F,
    _phantom: std::marker::PhantomData<fn(Args) -> (Fut, Output)>,
}

/// Build a tool from a function. The function must be `Send + Sync + 'static`
/// and take one typed `Args` argument.
///
/// # Errors
///
/// Returns [`ToolError`] when `name` or `description` are empty or the
/// function's signature cannot be turned into a JSON schema.
pub fn define_tool<Args, F, Fut, Output>(
    name: &str,
    description: &str,
    f: F,
) -> Result<Arc<dyn Tool>, ToolError>
where
    Args: serde::de::DeserializeOwned + Send + Sync + schemars::JsonSchema + 'static,
    F: Fn(ToolContext, Args) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = std::result::Result<Output, ToolError>> + Send + 'static,
    Output: Into<ToolOutput> + Send + Sync + 'static,
{
    define_tool_with_options(name, description, ToolOptions::default(), f)
}

/// Execution and presentation policies for a function tool.
pub struct ToolOptions {
    pub timeout: ToolTimeout,
    pub preview: fn(&serde_json::Value) -> crate::ToolPreview,
}
impl Default for ToolOptions {
    fn default() -> Self {
        Self {
            timeout: ToolTimeout::Default,
            preview: crate::ToolPreview::generic,
        }
    }
}

/// Build a tool with explicit execution and presentation policies.
///
/// # Errors
///
/// Returns [`ToolError`] under the same conditions as [`define_tool`].
pub fn define_tool_with_options<Args, F, Fut, Output>(
    name: &str,
    description: &str,
    options: ToolOptions,
    f: F,
) -> Result<Arc<dyn Tool>, ToolError>
where
    Args: serde::de::DeserializeOwned + Send + Sync + schemars::JsonSchema + 'static,
    F: Fn(ToolContext, Args) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = std::result::Result<Output, ToolError>> + Send + 'static,
    Output: Into<ToolOutput> + Send + Sync + 'static,
{
    validate_definition(name, description)?;
    let settings = schemars::generate::SchemaSettings::default().with(|settings| {
        settings.inline_subschemas = true;
        settings.meta_schema = None;
    });
    let schema = settings.into_generator().into_root_schema_for::<Args>();
    let schema_value = serde_json::to_value(schema).map_err(|error| {
        ToolError::Execution(format!(
            "cannot serialize schema for tool '{name}': {error}"
        ))
    })?;

    Ok(Arc::new(FnTool {
        name: name.to_string(),
        description: description.to_string(),
        schema: schema_value,
        timeout: options.timeout,
        preview: options.preview,
        execute: f,
        _phantom: std::marker::PhantomData,
    }))
}

fn validate_definition(name: &str, description: &str) -> Result<(), ToolError> {
    if name.trim().is_empty() {
        return Err(ToolError::Execution(
            "tool name cannot be empty".to_string(),
        ));
    }
    if description.trim().is_empty() {
        return Err(ToolError::Execution(
            "tool description cannot be empty".to_string(),
        ));
    }
    Ok(())
}

#[async_trait::async_trait]
impl<Args, F, Fut, Output> Tool for FnTool<Args, F, Fut, Output>
where
    Args: serde::de::DeserializeOwned + Send + Sync + 'static,
    F: Fn(ToolContext, Args) -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = std::result::Result<Output, ToolError>> + Send + 'static,
    Output: Into<ToolOutput> + Send + Sync + 'static,
{
    fn preview(&self, arguments: &serde_json::Value) -> crate::ToolPreview {
        (self.preview)(arguments)
    }
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn timeout(&self) -> ToolTimeout {
        self.timeout
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.schema.clone()
    }

    async fn execute(
        &self,
        ctx: ToolContext,
        args: serde_json::Value,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let typed_args: Args = serde_json::from_value(args)
            .map_err(|e| ToolError::Execution(format!("invalid arguments: {e}")))?;
        (self.execute)(ctx, typed_args).await.map(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_effects_are_neither_serialized_nor_restored() {
        let output = ToolOutput {
            effects: vec![ToolEffect::SkillLoaded {
                name: "review".into(),
                tools: vec!["edit".into()],
            }],
            control: LoopControl::Yield,
            ..ToolOutput::default()
        };
        let mut record = serde_json::to_value(&output).unwrap();
        assert!(record.get("effects").is_none());
        let restored: ToolOutput = serde_json::from_value(record.clone()).unwrap();
        assert!(restored.effects.is_empty());
        assert_eq!(restored.control, LoopControl::Continue);
        assert!(record.get("control").is_none());
        record["effects"] = serde_json::json!(["edit"]);
        assert!(serde_json::from_value::<ToolOutput>(record).is_err());
    }

    #[tokio::test]
    async fn cancellation_wins_when_every_tool_branch_is_ready() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let context = ToolContext {
            session_id: crate::SessionId::new(),
            message_id: crate::MessageId::new(),
            part_id: crate::PartId::new(),
            cancellation,
            deadline: Some(std::time::Instant::now()),
        };

        let result = context.run(std::future::ready(())).await;

        assert!(matches!(result, Err(ToolError::Cancelled)));
    }

    #[test]
    fn define_tool_rejects_empty_metadata() {
        let empty_name = define_tool(" ", "description", |_, _: ()| async {
            Ok::<_, ToolError>("ok")
        });
        let empty_description =
            define_tool("name", "\t", |_, _: ()| async { Ok::<_, ToolError>("ok") });

        assert!(matches!(
            empty_name,
            Err(ToolError::Execution(message)) if message == "tool name cannot be empty"
        ));
        assert!(matches!(
            empty_description,
            Err(ToolError::Execution(message)) if message == "tool description cannot be empty"
        ));
    }

    #[test]
    fn generated_tool_schemas_inline_nested_arguments() {
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        #[schemars(title = "Entry", description = "A named entry")]
        struct Entry {
            name: String,
            limit: Option<std::num::NonZeroUsize>,
        }
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct Args {
            title: String,
            entries: Vec<Entry>,
        }
        let tool = define_tool("sample", "sample", |_, args: Args| async move {
            let entries = args
                .entries
                .iter()
                .map(|entry| format!("{}:{}", entry.name, entry.limit.map_or(10, |n| n.get())))
                .collect::<Vec<_>>();
            Ok(format!("{}:{}", args.title, entries.join(",")))
        })
        .unwrap();

        insta::assert_json_snapshot!(tool.parameters_schema(), @r#"
        {
          "properties": {
            "entries": {
              "items": {
                "description": "A named entry",
                "properties": {
                  "limit": {
                    "format": "uint",
                    "minimum": 1,
                    "type": [
                      "integer",
                      "null"
                    ]
                  },
                  "name": {
                    "type": "string"
                  }
                },
                "required": [
                  "name"
                ],
                "title": "Entry",
                "type": "object"
              },
              "type": "array"
            },
            "title": {
              "type": "string"
            }
          },
          "required": [
            "title",
            "entries"
          ],
          "title": "Args",
          "type": "object"
        }
        "#);
    }

    #[test]
    fn generated_tool_schemas_preserve_recursive_references() {
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct Node {
            value: String,
            children: Vec<Node>,
        }
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct Args {
            node: Node,
        }
        let tool = define_tool("tree", "tree", |_, args: Args| async move {
            Ok(format!("{}:{}", args.node.value, args.node.children.len()))
        })
        .unwrap();

        let schema = tool.parameters_schema();
        let reference = schema["properties"]["node"]["properties"]["children"]["items"]["$ref"]
            .as_str()
            .unwrap();
        let target = schema
            .pointer(reference.strip_prefix('#').unwrap())
            .unwrap();
        assert_eq!(target["type"], "object");
        assert_eq!(target["properties"]["value"]["type"], "string");
        assert!(schema.get("$schema").is_none());
        assert_eq!(schema["title"], "Args");
    }

    #[tokio::test]
    async fn optional_tool_parameters_preserve_nullable_types_and_execution() {
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct Args {
            path: String,
            limit: Option<std::num::NonZeroUsize>,
        }
        let tool = define_tool("read", "read", |_, args: Args| async move {
            Ok(format!(
                "{}:{}",
                args.path,
                args.limit.map_or(10, |n| n.get())
            ))
        })
        .unwrap();
        let schema = tool.parameters_schema();
        assert_eq!(
            schema["properties"]["limit"]["type"],
            serde_json::json!(["integer", "null"])
        );
        assert_eq!(schema["properties"]["limit"]["minimum"], 1);
        assert_eq!(schema["required"], serde_json::json!(["path"]));
        let context = ToolContext {
            session_id: crate::SessionId::new(),
            message_id: crate::MessageId::new(),
            part_id: crate::PartId::new(),
            cancellation: CancellationToken::new(),
            deadline: None,
        };
        for args in [
            serde_json::json!({"path": "file"}),
            serde_json::json!({"path": "file", "limit": null}),
            serde_json::json!({"path": "file", "limit": 10}),
        ] {
            assert_eq!(
                tool.execute(context.clone(), args).await.unwrap().text,
                "file:10"
            );
        }
        assert!(tool
            .execute(context, serde_json::json!({"path": "file", "limit": 0}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn instructions_wrapper_preserves_tool_contract_and_execution() {
        let tool = define_tool_with_options(
            "sample",
            "sample tool",
            ToolOptions {
                timeout: ToolTimeout::Disabled,
                ..Default::default()
            },
            |_, fail: bool| async move {
                if fail {
                    Err(ToolError::Execution("failure".into()))
                } else {
                    Ok("output")
                }
            },
        )
        .unwrap();
        let definition = serde_json::to_value(tool.definition()).unwrap();
        let wrapped = with_tool_instructions(tool, "module rules");
        assert_eq!(wrapped.instructions(), Some("module rules"));
        assert_eq!(wrapped.timeout(), ToolTimeout::Disabled);
        assert_eq!(
            serde_json::to_value(wrapped.definition()).unwrap(),
            definition
        );
        let context = ToolContext {
            session_id: crate::SessionId::new(),
            message_id: crate::MessageId::new(),
            part_id: crate::PartId::new(),
            cancellation: CancellationToken::new(),
            deadline: None,
        };
        assert_eq!(
            wrapped
                .execute(context.clone(), false.into())
                .await
                .unwrap()
                .text,
            "output"
        );
        assert!(matches!(wrapped.execute(context, true.into()).await,
            Err(ToolError::Execution(message)) if message == "failure"));
    }
}
