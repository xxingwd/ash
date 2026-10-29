use crate::{
    app::request,
    runtime::{AgentWait, Command, Queued, Reply, Reservation, Runtime},
    storage::Result,
    Session,
};
use ash_core::{
    AppError, AshError, Input, MessageId, ReceivedInput, SessionId, Tool, ToolContext, ToolError,
    ToolOutput, ToolTimeout,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

pub(crate) fn tools(
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    session: &Session,
) -> Vec<Arc<dyn Tool>> {
    [
        "agent",
        "message",
        "agent_status",
        "remove_agent",
        "wait_agent",
    ]
    .into_iter()
    .filter(|name| session.parent_id.is_none() || matches!(*name, "message" | "agent_status"))
    .map(|name| {
        Arc::new(AgentTool {
            name,
            instructions: (name == "agent_status").then(|| format!("Your session_id is {}. Parent session_id: {}. Use message with a session_id to report results explicitly; Execution completion does not send a reply. Root agents can delegate with agent using profile default, explore or review. wait_agent requires explicit child session_ids.", session.id, session.parent_id.map_or_else(|| "none (root)".into(), |id| id.to_string()))),
            sender: sender.clone(),
            bytes: bytes.clone(),
        }) as Arc<dyn Tool>
    })
    .collect()
}
struct AgentTool {
    name: &'static str,
    instructions: Option<String>,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
}
#[async_trait::async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str {
        self.name
    }
    fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }
    fn description(&self) -> &str {
        match self.name {
            "agent" => "Create a direct child agent using the current default model in the same project and enqueue its initial message. Only the root agent can create children.",
            "message" => "Enqueue a message for your parent or direct child using its session_id. Messages are durable and may arrive while the receiver is running.",
            "agent_status" => "Read the current state of yourself, your parent and your direct children.",
            "remove_agent" => "Stop a direct child, wait for its active work to end, and permanently delete its session and history. Delivered messages in other sessions remain available.",
            _ => "Wait for selected direct children to finish, then stop their scheduling and receive their pending replies in this tool result. Does not consume a model or tool concurrency permit.",
        }
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Disabled
    }
    fn acquires_tool_permit(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        let properties = match self.name {
            "agent" => {
                json!({ "message":{ "type":"string"} ,"profile":{ "type":"string"} })
            }
            "message" => {
                json!({ "session_id":{ "type":"string"} ,"message":{ "type":"string"} ,"in_reply_to":{ "type":"string"} })
            }
            "remove_agent" => json!({ "session_id":{ "type":"string"} }),
            "wait_agent" => {
                json!({ "session_ids":{ "type":"array","items":{ "type":"string"} ,"minItems":1,"maxItems":32} })
            }
            _ => json!({}),
        };
        let required = match self.name {
            "agent" => vec!["message"],
            "message" => vec!["session_id", "message"],
            "remove_agent" => vec!["session_id"],
            "wait_agent" => vec!["session_ids"],
            _ => vec![],
        };
        json!({ "type":"object","properties":properties,"required":required,"additionalProperties":false})
    }
    async fn execute(
        &self,
        context: ToolContext,
        args: Value,
    ) -> std::result::Result<ToolOutput, ToolError> {
        let sender = self
            .sender
            .upgrade()
            .ok_or_else(|| ToolError::Execution("host is closed".into()))?;
        let weight = serde_json::to_vec(&args)
            .map_err(|e| ToolError::Execution(e.to_string()))?
            .len();
        request(&sender, &self.bytes, weight, |reply| Command::Tool {
            context,
            name: self.name,
            args,
            reply,
        })
        .await
        .map_err(|e| ToolError::Execution(e.to_string()))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spawn {
    message: String,
    profile: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendMessage {
    session_id: SessionId,
    message: String,
    in_reply_to: Option<MessageId>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    session_id: SessionId,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    session_ids: Vec<SessionId>,
}
fn args<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| AshError::Config(e.to_string()))
}
impl Runtime {
    pub(crate) fn validate_context(&self, context: &ToolContext) -> Result<()> {
        let active = self
            .active
            .get(&context.session_id)
            .ok_or(AppError::Conflict)?;
        if active.message.id != context.message_id {
            return Err(AppError::Conflict.into());
        }
        if context.cancellation.is_cancelled() {
            return Err(AshError::Cancelled);
        }
        if self.is_stopping(&active.session) {
            return Err(AppError::Busy.into());
        }
        Ok(())
    }
    pub(crate) async fn authorize_message(
        &self,
        context: &ToolContext,
        target: &Session,
    ) -> Result<()> {
        let source = self.store.session(context.session_id).await?;
        if target.parent_id == Some(source.id) || source.parent_id == Some(target.id) {
            Ok(())
        } else {
            Err(AppError::Forbidden.into())
        }
    }
    pub(crate) async fn tool(
        &mut self,
        context: ToolContext,
        name: &'static str,
        value: Value,
        reply: Reply<ToolOutput>,
    ) {
        if let Err(error) = self.validate_context(&context) {
            let _ = reply.send(Err(error));
            return;
        }
        if name == "remove_agent" {
            let result = async {
                let request: Target = args(value)?;
                let target = self.store.session(request.session_id).await?;
                if target.parent_id != Some(context.session_id) {
                    return Err(AppError::Forbidden.into());
                }
                Ok(target)
            }
            .await;
            match result {
                Ok(target) => {
                    self.delete_session(
                        target.id,
                        target.revision,
                        crate::runtime::DeleteReply::Tool(reply),
                    )
                    .await
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
            return;
        }
        if name == "wait_agent" {
            let result = async {
                let request: Wait = args(value)?;
                let mut targets = request.session_ids;
                targets.sort();
                targets.dedup();
                if targets.is_empty() || targets.len() > 32 {
                    return Err(AppError::PayloadTooLarge.into());
                }
                for target in &targets {
                    let session = self.store.session(*target).await?;
                    if session.parent_id != Some(context.session_id) {
                        return Err(AppError::Forbidden.into());
                    }
                    if self.active.len() >= 32
                        && !self.active.contains_key(target)
                        && self.store.queued_count(*target).await? > 0
                    {
                        return Err(AppError::Overloaded.into());
                    }
                }
                Ok(targets)
            }
            .await;
            match result {
                Ok(targets) => {
                    self.waits.push(AgentWait {
                        context: context.clone(),
                        targets,
                        reply,
                    });
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
            return;
        }
        let result = self.execute_tool(&context, name, value).await;
        let _ = reply.send(result);
    }
    async fn execute_tool(
        &mut self,
        context: &ToolContext,
        name: &str,
        value: Value,
    ) -> Result<ToolOutput> {
        let source = self.store.session(context.session_id).await?;
        match name {
            "agent" => {
                let request: Spawn = args(value)?;
                if source.parent_id.is_some() {
                    return Err(AppError::Forbidden.into());
                }
                if request.message.trim().is_empty() {
                    return Err(AshError::Config("message must not be empty".into()));
                }
                if self.store.sessions(None, Some(source.id)).await?.len() >= 200 {
                    return Err(AppError::Overloaded.into());
                }
                let id = SessionId::new();
                self.create_session(
                    id,
                    source.project_id,
                    Some(source.id),
                    request.profile,
                    None,
                )
                .await?;
                self.send_input(
                    id,
                    MessageId::new(),
                    Input::from(request.message),
                    None,
                    Some(context.clone()),
                    None,
                )
                .await?;
                Ok(json!({ "session_id":id}).to_string().into())
            }
            "message" => {
                let request: SendMessage = args(value)?;
                self.send_input(
                    request.session_id,
                    MessageId::new(),
                    request.message.into(),
                    request.in_reply_to,
                    Some(context.clone()),
                    None,
                )
                .await?;
                Ok(ToolOutput::default())
            }
            "agent_status" => {
                let _: std::collections::BTreeMap<String, serde::de::IgnoredAny> = args(value)?;
                let sessions = self.store.sessions(None, Some(source.root_id)).await?;
                let mut views = Vec::new();
                for session in sessions {
                    if session.id == source.id
                        || session.parent_id == Some(source.id)
                        || source.parent_id == Some(session.id)
                    {
                        views.push(self.view(session.id).await?);
                    }
                }
                Ok(serde_json::to_string(&views)
                    .map_err(|e| AshError::Config(e.to_string()))?
                    .into())
            }
            _ => Err(AshError::Config("unknown collaboration tool".into())),
        }
    }
    pub(crate) async fn settle_waits(&mut self) {
        let waits = std::mem::take(&mut self.waits);
        for wait in waits {
            if wait.reply.is_closed() || self.validate_context(&wait.context).is_err() {
                let _ = wait.reply.send(Err(AshError::Cancelled));
                continue;
            }
            let busy = wait
                .targets
                .iter()
                .any(|id| self.active.contains_key(id) || self.scheduler.is_enabled(id));
            if busy {
                self.waits.push(wait);
                continue;
            }
            let result = self.reserve_replies(&wait).await;
            let _ = wait.reply.send(result);
        }
    }
    async fn reserve_replies(&mut self, wait: &AgentWait) -> Result<ToolOutput> {
        let entries = self
            .store
            .wait_inputs(wait.context.session_id, wait.targets.clone())
            .await?;
        let mut messages = Vec::new();
        let mut reservations = Vec::new();
        for entry in entries {
            if self.reservations.contains_key(&entry.id) {
                continue;
            }
            let source = entry.source.as_ref().ok_or(AppError::Conflict)?;
            let sender = source.session_id;
            messages.push(ReceivedInput {
                message_id: entry.id,
                session_id: sender,
                input: entry.input_content(),
            });
            reservations.push((
                entry.id,
                Reservation {
                    owner: wait.context.message_id,
                    part_id: wait.context.part_id,
                    input: entry,
                },
            ));
        }
        self.reservations.extend(reservations);
        Ok(ToolOutput {
            messages,
            ..ToolOutput::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_schema_only_exposes_message_and_profile() {
        let (sender, _) = mpsc::channel(1);
        let tool = AgentTool {
            name: "agent",
            instructions: None,
            sender: sender.downgrade(),
            bytes: Arc::new(Semaphore::new(1)),
        };
        insta::assert_json_snapshot!(tool.parameters_schema(), @r#"
        {
          "additionalProperties": false,
          "properties": {
            "message": {
              "type": "string"
            },
            "profile": {
              "type": "string"
            }
          },
          "required": [
            "message"
          ],
          "type": "object"
        }
        "#);
    }

    #[test]
    fn agent_rejects_model_overrides() {
        assert!(matches!(
            args::<Spawn>(json!({"message": "work", "model": "p/other"})),
            Err(AshError::Config(error)) if error.contains("unknown field `model`")
        ));
    }
}
