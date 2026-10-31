use crate::{
    app::request,
    runtime::{Command, Queued, Reply, RequestWait, Reservation, Runtime, WaitKind},
    storage::Result,
    Session,
};
use ash_core::{
    AppError, AshError, Input, MessageId, MessageRef, ReceivedInput, ReplyMode, SessionId, Tool,
    ToolContext, ToolError, ToolOutput, ToolTimeout,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

pub(crate) struct Collaboration {
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    tools: Vec<Arc<dyn Tool>>,
}
impl Collaboration {
    pub fn new(sender: mpsc::WeakSender<Queued>, bytes: Arc<Semaphore>, session: &Session) -> Self {
        Self {
            tools: tools(sender.clone(), bytes.clone(), session),
            sender,
            bytes,
        }
    }
}
#[async_trait::async_trait]
impl ash_core::Extension for Collaboration {
    fn kind(&self) -> ash_core::ExtensionKind {
        ash_core::ExtensionKind::Collaboration
    }
    async fn prepare(
        &self,
        context: &ash_core::PrepareContext<'_>,
    ) -> Result<ash_core::PrepareOutput> {
        let sender = self.sender.upgrade().ok_or(AppError::StorageUnavailable)?;
        let agents = request(&sender, &self.bytes, 0, |reply| Command::AgentOverview {
            session_id: context.session_id,
            message_id: context.message_id,
            reply,
        })
        .await?;
        Ok(ash_core::PrepareOutput::Collaboration {
            agents,
            tools: matches!(context.boundary, ash_core::PrepareBoundary::Start)
                .then(|| self.tools.clone()),
        })
    }
}

pub(crate) fn tools(
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    session: &Session,
) -> Vec<Arc<dyn Tool>> {
    [
        "create_agent",
        "send_message",
        "cancel_request",
        "agent_status",
        "remove_agent",
    ]
    .into_iter()
    .filter(|name| {
        session.parent_id.is_none()
            || matches!(*name, "send_message" | "cancel_request" | "agent_status")
    })
    .map(|name| {
        Arc::new(AgentTool {
            name,
            sender: sender.clone(),
            bytes: bytes.clone(),
        }) as Arc<dyn Tool>
    })
    .collect()
}
struct AgentTool {
    name: &'static str,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
}
#[async_trait::async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        match self.name {
            "create_agent" => "Create a direct child in the same project using the current default model. The host generates and returns its session_id. Optional message uses send_message semantics. Only roots can create children.",
            "send_message" => "Enqueue a durable input to your parent or direct child. reply_mode defaults to none (delivery only); sync waits for this request's final result in this tool call (direct children only, independent of queued inputs); async delivers the final result as a later input. Reuse request_id on retry. Sending never interrupts other work.",
            "cancel_request" => "Cancel only a request you sent, by its input request_id. Withdraw queued input or cancel its exact execution and wait for cleanup. Does not stop the target's other requests or queue.",
            "agent_status" => "Read current state of yourself, your parent and direct children. IDs and relationships are supplied in agents context.",
            _ => "Stop a direct child, wait for active work to end, and permanently delete its session and history. Delivered messages elsewhere remain available.",
        }
    }
    fn timeout(&self) -> ToolTimeout {
        ToolTimeout::Disabled
    }
    fn acquires_tool_permit(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        let mode = json!({"type":"string","enum":["none","sync","async"],"default":"none"});
        let (properties, required) = match self.name {
            "create_agent" => (
                json!({"message":{"type":"string"},"profile":{"type":"string"},"reply_mode":mode}),
                vec![],
            ),
            "send_message" => (
                json!({"session_id":{"type":"string"},"request_id":{"type":"string"},"message":{"type":"string"},"in_reply_to":{"type":"string"},"reply_mode":mode}),
                vec!["session_id", "message"],
            ),
            "cancel_request" => (json!({"request_id":{"type":"string"}}), vec!["request_id"]),
            "remove_agent" => (json!({"session_id":{"type":"string"}}), vec!["session_id"]),
            _ => (json!({}), vec![]),
        };
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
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
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CreateAgent {
    message: Option<String>,
    profile: Option<String>,
    #[serde(default)]
    reply_mode: ReplyMode,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendMessage {
    session_id: SessionId,
    request_id: Option<MessageId>,
    message: String,
    in_reply_to: Option<MessageId>,
    #[serde(default)]
    reply_mode: ReplyMode,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    session_id: SessionId,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRequest {
    request_id: MessageId,
}
enum Submitted {
    Request(crate::storage::AgentRequest),
    Empty(SessionId),
}
fn args<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| AshError::Config(e.to_string()))
}
fn source(context: &ToolContext) -> MessageRef {
    MessageRef {
        session_id: context.session_id,
        message_id: context.message_id,
        part_id: Some(context.part_id),
    }
}
fn request_id(context: &ToolContext) -> MessageId {
    MessageId::from(uuid::Uuid::from(context.part_id))
}
impl Runtime {
    pub(crate) async fn agent_overview(
        &self,
        source: SessionId,
        message_id: MessageId,
    ) -> Result<Vec<ash_core::AgentSummary>> {
        let active = self.active.get(&source).ok_or(AppError::Conflict)?;
        if active.message.id != message_id {
            return Err(AppError::Conflict.into());
        }
        let sessions = self
            .store
            .sessions(None, Some(active.session.root_id))
            .await?;
        let mut summaries = Vec::new();
        for session in sessions.into_iter().filter(|session| {
            session.id == source
                || session.parent_id == Some(source)
                || active.session.parent_id == Some(session.id)
        }) {
            summaries.push(ash_core::AgentSummary {
                session_id: session.id,
                parent_id: session.parent_id,
                name: session.name,
                running: self.active.contains_key(&session.id),
                queued: self.store.queued_count(session.id).await?,
            });
        }
        Ok(summaries)
    }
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
        if name == "cancel_request" {
            let result = async {
                let input: CancelRequest = args(value)?;
                let request = self.store.agent_request(input.request_id).await?;
                if request.source.session_id != context.session_id {
                    return Err(AppError::Forbidden.into());
                }
                self.cancel_request(input.request_id).await
            }
            .await;
            self.respond_request(context, result, WaitKind::Cancel, reply)
                .await;
            return;
        }
        if matches!(name, "create_agent" | "send_message") {
            let result = self.submit_request(&context, name, value).await;
            match result {
                Ok(Submitted::Request(request)) => {
                    self.respond_request(context, Ok(request), WaitKind::Reply, reply)
                        .await
                }
                Ok(Submitted::Empty(id)) => {
                    let _ = reply.send(Ok(json!({"session_id":id}).to_string().into()));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
            return;
        }
        let result = async {
            let _: std::collections::BTreeMap<String, serde::de::IgnoredAny> = args(value)?;
            let source = self.store.session(context.session_id).await?;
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
        .await;
        let _ = reply.send(result);
    }
    async fn respond_request(
        &mut self,
        context: ToolContext,
        result: Result<crate::storage::AgentRequest>,
        kind: WaitKind,
        reply: Reply<ToolOutput>,
    ) {
        match result {
            Ok(request)
                if (kind == WaitKind::Cancel || request.mode == ReplyMode::Sync)
                    && request.result.is_none() =>
            {
                self.waits.push(RequestWait {
                    context,
                    request_id: request.id,
                    kind,
                    reply,
                });
            }
            Ok(request) => {
                let result = if kind == WaitKind::Reply && request.mode == ReplyMode::Sync {
                    self.reserve_sync_result(&context, &request).await
                } else {
                    Ok(request_output(&request))
                };
                let _ = reply.send(result);
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
    }
    fn check_sync_capacity(&self, context: &ToolContext, mode: ReplyMode) -> Result<()> {
        if mode == ReplyMode::Sync {
            let owners = self
                .waits
                .iter()
                .filter(|wait| wait.kind == WaitKind::Reply)
                .map(|wait| wait.context.session_id)
                .collect::<std::collections::HashSet<_>>();
            if !owners.contains(&context.session_id) && owners.len() >= 32 {
                return Err(AppError::Overloaded.into());
            }
        }
        Ok(())
    }
    async fn submit_request(
        &mut self,
        context: &ToolContext,
        name: &str,
        value: Value,
    ) -> Result<Submitted> {
        match name {
            "create_agent" => self.create_agent(context, value).await,
            _ => self.send_message(context, value).await,
        }
    }
    async fn create_agent(&mut self, context: &ToolContext, value: Value) -> Result<Submitted> {
        let caller = self.store.session(context.session_id).await?;
        let request: CreateAgent = args(value)?;
        let spec = serde_json::to_value(&request).map_err(|e| AshError::Config(e.to_string()))?;
        self.check_sync_capacity(context, request.reply_mode)?;
        if caller.parent_id.is_some() {
            return Err(AppError::Forbidden.into());
        }
        if request.message.is_none() && request.reply_mode != ReplyMode::None {
            return Err(AshError::Config("reply_mode requires message".into()));
        }
        if self.store.sessions(None, Some(caller.root_id)).await?.len() >= 200 {
            return Err(AppError::Overloaded.into());
        }
        // Host-generated identity stays stable when this exact tool call is retried.
        let id = SessionId::from(uuid::Uuid::from(context.part_id));
        let session = self
            .new_session(
                id,
                caller.project_id,
                Some(caller.id),
                request.profile,
                None,
            )
            .await?;
        let initial = request
            .message
            .map(|message| {
                let input = Input::from(message);
                input.validate()?;
                Ok::<_, AshError>((request_id(context), input, None, request.reply_mode))
            })
            .transpose()?;
        let (session, input, fresh) = self
            .store
            .create_agent(session, source(context), spec, initial)
            .await?;
        let Some(input) = input else {
            self.publish_session(session.id).await?;
            // Empty creation has no request to wait for.
            return Ok(Submitted::Empty(session.id));
        };
        self.publish_submission(session, input, fresh).await
    }
    async fn send_message(&mut self, context: &ToolContext, value: Value) -> Result<Submitted> {
        let request: SendMessage = args(value)?;
        self.check_sync_capacity(context, request.reply_mode)?;
        let session = self.store.session(request.session_id).await?;
        self.authorize_message(context, &session).await?;
        if request.reply_mode == ReplyMode::Sync && session.parent_id != Some(context.session_id) {
            return Err(AppError::Forbidden.into());
        }
        if self.is_stopping(&session) {
            return Err(AppError::Busy.into());
        }
        let input = Input::from(request.message);
        input.validate()?;
        let reply_to = if let Some(id) = request.in_reply_to {
            Some(self.store.message(id).await?.reference(None))
        } else {
            None
        };
        let id = request.request_id.unwrap_or_else(|| request_id(context));
        let branch = match self.store.agent_request(id).await {
            Ok(existing)
                if existing.source.session_id == context.session_id
                    && existing.target_session == session.id =>
            {
                self.store.message(id).await?.branch_id
            }
            Ok(_) => return Err(AppError::Conflict.into()),
            Err(AshError::App(AppError::NotFound)) => session.selected_branch_id,
            Err(error) => return Err(error),
        };
        let (input, fresh) = self
            .store
            .send_agent_request(
                branch,
                id,
                input,
                source(context),
                reply_to,
                request.reply_mode,
            )
            .await?;
        self.publish_submission(session, input, fresh).await
    }
    async fn publish_submission(
        &mut self,
        session: Session,
        input: Arc<ash_core::Message>,
        fresh: bool,
    ) -> Result<Submitted> {
        if fresh {
            self.scheduler.enable(session.id);
            self.publish(
                crate::Change::MessageUpsert {
                    message: input.clone(),
                },
                Some(&session),
            );
            self.publish_session(session.id).await?;
        }
        let request = self.store.agent_request(input.id).await?;
        Ok(Submitted::Request(request))
    }
    async fn cancel_request(&mut self, input: MessageId) -> Result<crate::storage::AgentRequest> {
        let request = self.store.cancel_agent_request(input).await?;
        if request.result.is_none() {
            if let Some(active) = self.active.get(&request.target_session) {
                if active.message.parent_id == Some(input) {
                    active.cancellation.cancel();
                }
            }
        } else if let Ok(session) = self.store.session(request.target_session).await {
            let message = self.store.message(input).await?;
            self.publish(crate::Change::MessageUpsert { message }, Some(&session));
            self.publish_session(session.id).await?;
        }
        Ok(request)
    }
    pub(crate) async fn settle_waits(&mut self) {
        let waits = std::mem::take(&mut self.waits);
        for wait in waits {
            if wait.reply.is_closed() || self.validate_context(&wait.context).is_err() {
                if wait.kind == WaitKind::Reply {
                    let _ = self.cancel_request(wait.request_id).await;
                }
                let _ = wait.reply.send(Err(AshError::Cancelled));
                continue;
            }
            match self.store.agent_request(wait.request_id).await {
                Ok(request) if request.result.is_none() => self.waits.push(wait),
                Ok(request) => {
                    let result = if wait.kind == WaitKind::Cancel {
                        Ok(request_output(&request))
                    } else {
                        self.reserve_sync_result(&wait.context, &request).await
                    };
                    let _ = wait.reply.send(result);
                }
                Err(error) => {
                    let _ = wait.reply.send(Err(error));
                }
            }
        }
    }
    async fn reserve_sync_result(
        &mut self,
        context: &ToolContext,
        request: &crate::storage::AgentRequest,
    ) -> Result<ToolOutput> {
        // Sync returns resume the current tool by exact request identity, not by
        // dequeueing ordinary input. Waiting for the queue head here could deadlock
        // the parent behind input that cannot run until this execution finishes.
        let message = self.store.message(request.notification_id).await?;
        let mut output = request_output(request);
        if !message.is_pending() {
            return Ok(output);
        }
        if self.reservations.contains_key(&message.id) {
            return Err(AppError::Conflict.into());
        }
        output.messages.push(ReceivedInput {
            message_id: message.id,
            session_id: request.target_session,
            input: message.input_content(),
        });
        self.reservations.insert(
            message.id,
            Reservation {
                owner: context.message_id,
                part_id: context.part_id,
                input: message,
            },
        );
        Ok(output)
    }
    pub(crate) async fn publish_request_notifications(&mut self) -> Result<()> {
        let notifications = self.store.request_notifications().await?;
        let pending = notifications
            .iter()
            .map(|(_, message)| message.id)
            .collect::<std::collections::HashSet<_>>();
        self.notified.retain(|id| pending.contains(id));
        for (request, message) in notifications {
            if !self.notified.insert(message.id) {
                continue;
            }
            let session = self.store.session(request.source.session_id).await?;
            self.publish(crate::Change::MessageUpsert { message }, Some(&session));
            if self.scheduler.can_wake(&session.id) && !self.is_stopping(&session) {
                self.scheduler.enable(session.id);
            }
            self.publish_session(session.id).await?;
        }
        Ok(())
    }
}
fn request_output(request: &crate::storage::AgentRequest) -> ToolOutput {
    json!({"session_id":request.target_session,"request_id":request.id,"execution_id":request.execution_id,"result":request.result}).to_string().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_agent_uses_default_model_and_generated_ids() {
        let (sender, _) = mpsc::channel(1);
        let tool = AgentTool {
            name: "create_agent",
            sender: sender.downgrade(),
            bytes: Arc::new(Semaphore::new(1)),
        };
        let schema = tool.parameters_schema();
        assert!(schema["properties"].get("model").is_none());
        assert!(schema["properties"].get("session_id").is_none());
        assert!(schema["properties"].get("request_id").is_none());
        assert!(args::<CreateAgent>(json!({"message":"work"})).is_ok());
        assert!(args::<CreateAgent>(json!({"message":"work","model":"other"})).is_err());
        assert!(args::<CreateAgent>(json!({"message":"work","session_id":"todo"})).is_err());
    }
}
