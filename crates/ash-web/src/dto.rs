//! Public protocol projections. Private provider continuation and prompts never cross this boundary.
use ash_core as core;
use base64::Engine;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Serialize, TS)]
pub struct Terminal {
    pub id: String,
    pub project_id: String,
    pub title: String,
}
impl From<ash_app::Terminal> for Terminal {
    fn from(terminal: ash_app::Terminal) -> Self {
        Self {
            id: terminal.id.to_string(),
            project_id: terminal.project_id.to_string(),
            title: terminal.title,
        }
    }
}

#[derive(Clone, Serialize, TS)]
pub struct DebugMessage {
    pub id: String,
    pub session_id: String,
    pub branch_id: String,
    pub parent_id: Option<String>,
    pub state: MessageState,
    pub reply_to: Option<MessageRef>,
    pub created_at: String,
    pub preview: String,
}
#[derive(Clone, Serialize, TS)]
pub struct DebugPage {
    pub messages: Vec<DebugMessage>,
    pub before: Option<String>,
}
impl From<ash_app::DebugPage> for DebugPage {
    fn from(page: ash_app::DebugPage) -> Self {
        Self {
            messages: page
                .messages
                .into_iter()
                .map(|message| DebugMessage {
                    id: message.id.to_string(),
                    session_id: message.session_id.to_string(),
                    branch_id: message.branch_id.to_string(),
                    parent_id: message.parent_id.map(|id| id.to_string()),
                    state: (&message.state).into(),
                    reply_to: message.reply_to.as_ref().map(Into::into),
                    created_at: message.created_at,
                    preview: message.preview,
                })
                .collect(),
            before: page.before.map(|id| id.to_string()),
        }
    }
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    Text { text: String },
    Image { media_type: String, data: String },
}
#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub content: Vec<Content>,
}
impl From<&core::Input> for Input {
    fn from(v: &core::Input) -> Self {
        Self {
            content: v
                .content
                .iter()
                .map(|c| match c {
                    core::Content::Text(text) => Content::Text { text: text.clone() },
                    core::Content::Image { media_type, data } => Content::Image {
                        media_type: media_type.clone(),
                        data: base64::engine::general_purpose::STANDARD.encode(data),
                    },
                })
                .collect(),
        }
    }
}
impl TryFrom<Input> for core::Input {
    type Error = core::AshError;
    fn try_from(v: Input) -> Result<Self, Self::Error> {
        Ok(Self {
            content: v
                .content
                .into_iter()
                .map(|c| match c {
                    Content::Text { text } => Ok(core::Content::Text(text)),
                    Content::Image { media_type, data } => {
                        let data = base64::engine::general_purpose::STANDARD
                            .decode(data)
                            .map_err(|e| core::AshError::Config(e.into()))?;
                        Ok(core::Content::Image {
                            media_type,
                            data: data.into(),
                        })
                    }
                })
                .collect::<Result<_, core::AshError>>()?,
        })
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Usage {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub generation_ms: u64,
}
impl From<core::Usage> for Usage {
    fn from(v: core::Usage) -> Self {
        Self {
            input_tokens: v.input_tokens,
            output_tokens: v.output_tokens,
            generation_ms: v.generation_ms,
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageResult {
    Yielded,
    Stopped { reason: String },
    Cancelled,
    Preserved,
    Interrupted,
    Truncated,
    Failed { error: String },
}
impl From<&core::MessageResult> for MessageResult {
    fn from(v: &core::MessageResult) -> Self {
        match v {
            core::MessageResult::Yielded => Self::Yielded,
            core::MessageResult::Stopped(reason) => Self::Stopped {
                reason: match reason {
                    core::StopReason::EndTurn => "end_turn".into(),
                    core::StopReason::MaxTokens => "max_tokens".into(),
                    core::StopReason::Other(s) => s.clone(),
                },
            },
            core::MessageResult::Cancelled => Self::Cancelled,
            core::MessageResult::Preserved => Self::Preserved,
            core::MessageResult::Interrupted => Self::Interrupted,
            core::MessageResult::Truncated => Self::Truncated,
            core::MessageResult::Failed(error) => Self::Failed {
                error: error.clone(),
            },
        }
    }
}
#[derive(Serialize, TS)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub current: bool,
    pub recent: bool,
}
impl From<ash_app::ModelOption> for ModelOption {
    fn from(value: ash_app::ModelOption) -> Self {
        Self {
            id: value.id,
            name: value.name,
            provider: value.provider,
            current: value.current,
            recent: value.recent,
        }
    }
}
#[derive(Serialize, TS)]
pub struct ModelDefaults {
    pub model: String,
    pub child_model: Option<String>,
}
impl From<ash_app::ModelDefaults> for ModelDefaults {
    fn from(value: ash_app::ModelDefaults) -> Self {
        Self {
            model: value.model,
            child_model: value.child_model,
        }
    }
}
#[derive(Serialize, TS)]
pub struct Models {
    pub current: String,
    pub choices: Vec<ModelOption>,
}
#[derive(Clone, Serialize, TS)]
pub struct Project {
    pub id: String,
    pub directory: String,
    pub name: Option<String>,
    pub archived: bool,
}
impl From<&ash_app::Project> for Project {
    fn from(v: &ash_app::Project) -> Self {
        Self {
            id: v.id.to_string(),
            directory: v.directory.to_string_lossy().into(),
            name: v.name.clone(),
            archived: v.archived,
        }
    }
}
#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scope {
    Projects,
    Project { project_id: String },
    Session { session_id: String },
}
impl TryFrom<Scope> for ash_app::Scope {
    type Error = core::AshError;
    fn try_from(v: Scope) -> Result<Self, Self::Error> {
        Ok(match v {
            Scope::Projects => Self::Projects,
            Scope::Project { project_id } => Self::Project {
                project_id: project_id
                    .parse()
                    .map_err(|e| core::AshError::config("invalid project id", e))?,
            },
            Scope::Session { session_id } => Self::Session {
                session_id: session_id
                    .parse()
                    .map_err(|e| core::AshError::config("invalid session id", e))?,
            },
        })
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Origin {
    pub session_id: String,
}
#[derive(Clone, Serialize, TS)]
pub struct StepPreview {
    pub id: String,
    pub body: StepPreviewBody,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepPreviewBody {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Image {
        alt: Option<String>,
    },
    Tool {
        name: String,
        phase: StepPhase,
        waiting_for_agent: bool,
    },
    Summary {
        phase: StepPhase,
    },
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    Preparing,
    Running,
    Finished,
    Failed,
    Cancelled,
}
impl From<ash_app::StepPhase> for StepPhase {
    fn from(v: ash_app::StepPhase) -> Self {
        match v {
            ash_app::StepPhase::Preparing => Self::Preparing,
            ash_app::StepPhase::Running => Self::Running,
            ash_app::StepPhase::Finished => Self::Finished,
            ash_app::StepPhase::Failed => Self::Failed,
            ash_app::StepPhase::Cancelled => Self::Cancelled,
        }
    }
}
impl From<&ash_app::StepPreview> for StepPreview {
    fn from(v: &ash_app::StepPreview) -> Self {
        use ash_app::StepPreviewBody as Body;
        Self {
            id: v.id.to_string(),
            body: match &v.body {
                Body::Text { text } => StepPreviewBody::Text { text: text.clone() },
                Body::Reasoning { text } => StepPreviewBody::Reasoning { text: text.clone() },
                Body::Image { alt } => StepPreviewBody::Image { alt: alt.clone() },
                Body::Tool {
                    name,
                    phase,
                    waiting_for_agent,
                } => StepPreviewBody::Tool {
                    name: name.clone(),
                    phase: (*phase).into(),
                    waiting_for_agent: *waiting_for_agent,
                },
                Body::Summary { phase } => StepPreviewBody::Summary {
                    phase: (*phase).into(),
                },
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub parent_id: Option<String>,
    pub root_id: String,
    pub selected_branch_id: String,
    pub name: String,
    pub title: Option<String>,
    pub model: String,
    pub profile: Option<String>,
    pub archived: bool,
    pub revision: String,
    pub origin: Option<Origin>,
    pub created_at: String,
    pub updated_at: String,
    pub active_message_id: Option<String>,
    pub active_started_at: Option<String>,
    pub last_result: Option<MessageResult>,
    pub queued: usize,
    pub dispatch_enabled: bool,
    pub bot_enabled: Option<bool>,
    pub stopping: bool,
    pub usage: Usage,
    pub current_step: Option<StepPreview>,
}
impl From<&ash_app::SessionView> for Session {
    fn from(v: &ash_app::SessionView) -> Self {
        let s = &v.session;
        Self {
            id: s.id.to_string(),
            project_id: s.project_id.to_string(),
            parent_id: s.parent_id.map(|id| id.to_string()),
            root_id: s.root_id.to_string(),
            selected_branch_id: s.selected_branch_id.to_string(),
            name: s.name.clone(),
            title: s.title.clone(),
            model: s.config.model.to_string(),
            profile: s.config.profile.as_ref().map(|p| p.name().to_owned()),
            archived: s.archived,
            revision: s.revision.to_string(),
            origin: s.origin.as_ref().map(|o| Origin {
                session_id: o.session_id.to_string(),
            }),
            created_at: s.created_at.clone(),
            updated_at: s.updated_at.clone(),
            active_message_id: v.active_message_id.map(|id| id.to_string()),
            active_started_at: v.active_started_at.clone(),
            last_result: v.last_result.as_ref().map(Into::into),
            queued: v.queued,
            dispatch_enabled: v.dispatch_enabled,
            bot_enabled: v.bot_enabled,
            stopping: v.stopping,
            usage: v.usage.into(),
            current_step: v.current_step.as_ref().map(Into::into),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Branch {
    pub id: String,
    pub session_id: String,
    pub fork_message_id: Option<String>,
    pub head_message_id: Option<String>,
}
impl From<&core::Branch> for Branch {
    fn from(b: &core::Branch) -> Self {
        Self {
            id: b.id.to_string(),
            session_id: b.session_id.to_string(),
            fork_message_id: b.fork_message_id.map(|id| id.to_string()),
            head_message_id: b.head_message_id.map(|id| id.to_string()),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct MessageRef {
    pub session_id: String,
    pub message_id: String,
    pub part_id: Option<String>,
}
impl From<&core::MessageRef> for MessageRef {
    fn from(r: &core::MessageRef) -> Self {
        Self {
            session_id: r.session_id.to_string(),
            message_id: r.message_id.to_string(),
            part_id: r.part_id.map(|id| id.to_string()),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct PartRef {
    pub session_id: String,
    pub message_id: String,
    pub part_id: String,
}
impl From<&core::PartRef> for PartRef {
    fn from(r: &core::PartRef) -> Self {
        Self {
            session_id: r.session_id.to_string(),
            message_id: r.message_id.to_string(),
            part_id: r.part_id.to_string(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Delivery {
    Queued,
    Claimed { by: String },
    Consumed { by: PartRef },
    Withdrawn { at: String },
}
impl From<&core::Delivery> for Delivery {
    fn from(value: &core::Delivery) -> Self {
        match value {
            core::Delivery::Queued => Self::Queued,
            core::Delivery::Claimed { by } => Self::Claimed { by: by.to_string() },
            core::Delivery::Consumed { by } => Self::Consumed { by: by.into() },
            core::Delivery::Withdrawn { at } => Self::Withdrawn { at: at.clone() },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Execution {
    Running {
        started_at: String,
        usage: Usage,
    },
    Finished {
        started_at: String,
        finished_at: String,
        result: MessageResult,
        usage: Usage,
    },
}
impl From<&core::MessageExecution> for Execution {
    fn from(value: &core::MessageExecution) -> Self {
        match value {
            core::MessageExecution::Running { started_at, usage } => Self::Running {
                started_at: started_at.clone(),
                usage: (*usage).into(),
            },
            core::MessageExecution::Finished {
                started_at,
                finished_at,
                result,
                usage,
            } => Self::Finished {
                started_at: started_at.clone(),
                finished_at: finished_at.clone(),
                result: result.into(),
                usage: (*usage).into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum MessageState {
    User {
        mode: InputMode,
        origin: InputOrigin,
        queue_order: String,
        queue: Delivery,
    },
    Assistant {
        execution: Execution,
    },
    System {
        execution: Execution,
    },
}
impl From<&core::MessageState> for MessageState {
    fn from(value: &core::MessageState) -> Self {
        match value {
            core::MessageState::Input {
                order,
                delivery,
                mode,
                origin,
            } => Self::User {
                mode: (*mode).into(),
                origin: origin.into(),
                queue_order: order.0.to_string(),
                queue: delivery.into(),
            },
            core::MessageState::Assistant { execution } => Self::Assistant {
                execution: execution.into(),
            },
            core::MessageState::Compaction { execution } => Self::System {
                execution: execution.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResultContent {
    Text { text: String },
    Image { media_type: String, url: String },
}
#[derive(Clone, Serialize, TS)]
pub struct ResultInput {
    pub content: Vec<ResultContent>,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResult {
    Ok {
        text: String,
        attachments: Vec<ResultContent>,
    },
    Error {
        error: String,
    },
}
#[derive(Clone, Serialize, TS)]
pub struct ToolSummary {
    pub success: bool,
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PartDurability {
    Temporary,
    Confirmed,
}
impl From<ash_app::PartDurability> for PartDurability {
    fn from(value: ash_app::PartDurability) -> Self {
        match value {
            ash_app::PartDurability::Temporary => Self::Temporary,
            ash_app::PartDurability::Confirmed => Self::Confirmed,
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResultResponse {
    NotReady,
    Available {
        part_id: String,
        durability: PartDurability,
        content: ToolResult,
    },
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolInputResponse {
    NotReady,
    Available {
        part_id: String,
        durability: PartDurability,
        #[ts(type = "Json")]
        content: serde_json::Value,
    },
}
impl From<ash_app::ToolInputResponse> for ToolInputResponse {
    fn from(response: ash_app::ToolInputResponse) -> Self {
        match response {
            ash_app::ToolInputResponse::NotReady => Self::NotReady,
            ash_app::ToolInputResponse::Available {
                part_id,
                durability,
                content,
            } => Self::Available {
                part_id: part_id.to_string(),
                durability: durability.into(),
                content,
            },
        }
    }
}
impl ToolResultResponse {
    pub fn from_app(
        value: &ash_app::ToolResultResponse,
        session: core::SessionId,
        message: core::MessageId,
    ) -> Self {
        match value {
            ash_app::ToolResultResponse::NotReady => Self::NotReady,
            ash_app::ToolResultResponse::Available {
                part_id,
                durability,
                content,
            } => Self::Available {
                part_id: part_id.to_string(),
                durability: (*durability).into(),
                content: ToolResult::from_core(content, session, message, *part_id),
            },
        }
    }
}
fn attachment_url(
    session: core::SessionId,
    message: core::MessageId,
    part: core::PartId,
    position: u32,
) -> String {
    format!("/api/session/attachment?session_id={session}&message_id={message}&part_id={part}&position={position}")
}
impl ToolResult {
    fn from_core(
        r: &Result<core::ToolOutput, String>,
        session: core::SessionId,
        message: core::MessageId,
        part: core::PartId,
    ) -> Self {
        let mut position = 0;
        let mut content = |content: &core::Content| match content {
            core::Content::Text(text) => ResultContent::Text { text: text.clone() },
            core::Content::Image { media_type, .. } => {
                let url = attachment_url(session, message, part, position);
                position += 1;
                ResultContent::Image {
                    media_type: media_type.clone(),
                    url,
                }
            }
        };
        match r {
            Ok(o) => Self::Ok {
                text: o.text.clone(),
                attachments: o.attachments.iter().map(&mut content).collect(),
            },
            Err(error) => Self::Error {
                error: error.clone(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolProgress {
    Preparing {
        preview: ToolPreview,
    },
    Running {
        preview: ToolPreview,
    },
    Finished {
        preview: ToolPreview,
        result: ToolSummary,
    },
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SummaryProgress {
    Running {
        started_at: String,
    },
    Finished {
        text: String,
        covered_through: String,
        covered_part: Option<String>,
        #[ts(type = "number")]
        elapsed_seconds: u64,
    },
    Failed {
        #[ts(type = "number")]
        elapsed_seconds: u64,
        error: String,
    },
    Cancelled {
        #[ts(type = "number")]
        elapsed_seconds: u64,
    },
}
impl From<&core::SummaryProgress> for SummaryProgress {
    fn from(progress: &core::SummaryProgress) -> Self {
        match progress {
            core::SummaryProgress::Running { started_at } => Self::Running {
                started_at: started_at.clone(),
            },
            core::SummaryProgress::Finished {
                text,
                covered_through,
                covered_part,
                elapsed_seconds,
                ..
            } => Self::Finished {
                text: text.clone(),
                covered_through: covered_through.to_string(),
                covered_part: covered_part.map(|id| id.to_string()),
                elapsed_seconds: *elapsed_seconds,
            },
            core::SummaryProgress::Failed {
                elapsed_seconds,
                error,
            } => Self::Failed {
                elapsed_seconds: *elapsed_seconds,
                error: error.clone(),
            },
            core::SummaryProgress::Cancelled { elapsed_seconds } => Self::Cancelled {
                elapsed_seconds: *elapsed_seconds,
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct InstructionFile {
    pub path: String,
    pub body: String,
}

#[derive(Clone, Serialize, TS)]
pub struct CatalogEntry {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Serialize, TS)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
}

#[derive(Clone, Serialize, TS)]
pub struct ActiveSkill {
    pub name: String,
    pub source: Option<String>,
    pub body: String,
    pub tools: Vec<String>,
}

#[derive(Clone, Serialize, TS)]
pub struct McpServerListing {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub tools: Vec<CatalogEntry>,
}

#[derive(Clone, Serialize, TS)]
pub struct EnvironmentContext {
    pub cwd: String,
    pub date: String,
    pub utc_offset: String,
    pub os: String,
    pub arch: String,
}

#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextUpdate {
    Section {
        source: String,
        key: String,
        text: Option<String>,
    },
    Environment {
        environment: EnvironmentContext,
    },
    Instructions {
        files: Vec<InstructionFile>,
    },
    SkillCatalog {
        entries: Vec<SkillEntry>,
    },
    ActiveSkill {
        skill: Option<ActiveSkill>,
    },
    McpCatalog {
        servers: Vec<McpServerListing>,
    },
}

impl From<&core::InstructionFile> for InstructionFile {
    fn from(value: &core::InstructionFile) -> Self {
        Self {
            path: value.path.clone(),
            body: value.body.clone(),
        }
    }
}

impl From<&core::CatalogEntry> for CatalogEntry {
    fn from(value: &core::CatalogEntry) -> Self {
        Self {
            name: value.name.clone(),
            description: value.description.clone(),
        }
    }
}

impl From<&core::SkillEntry> for SkillEntry {
    fn from(value: &core::SkillEntry) -> Self {
        Self {
            name: value.name.clone(),
            description: value.description.clone(),
            tools: value.tools.clone(),
        }
    }
}

impl From<&core::ActiveSkill> for ActiveSkill {
    fn from(value: &core::ActiveSkill) -> Self {
        Self {
            name: value.name.clone(),
            source: value.source.clone(),
            body: value.body.clone(),
            tools: value.tools.clone(),
        }
    }
}

impl From<&core::McpServerListing> for McpServerListing {
    fn from(value: &core::McpServerListing) -> Self {
        Self {
            name: value.name.clone(),
            description: value.description.clone(),
            instructions: value.instructions.clone(),
            tools: value.tools.iter().map(Into::into).collect(),
        }
    }
}

impl From<&core::ContextUpdate> for ContextUpdate {
    fn from(value: &core::ContextUpdate) -> Self {
        match value {
            core::ContextUpdate::Section { source, key, text } => Self::Section {
                source: source.clone(),
                key: key.clone(),
                text: text.clone(),
            },
            core::ContextUpdate::Environment { environment } => Self::Environment {
                environment: EnvironmentContext {
                    cwd: environment.cwd.clone(),
                    date: environment.date.clone(),
                    utc_offset: environment.utc_offset.clone(),
                    os: environment.os.clone(),
                    arch: environment.arch.clone(),
                },
            },
            core::ContextUpdate::Instructions { files } => Self::Instructions {
                files: files.iter().map(Into::into).collect(),
            },
            core::ContextUpdate::SkillCatalog { entries } => Self::SkillCatalog {
                entries: entries.iter().map(Into::into).collect(),
            },
            core::ContextUpdate::ActiveSkill { skill } => Self::ActiveSkill {
                skill: skill.as_ref().map(Into::into),
            },
            core::ContextUpdate::McpCatalog { servers } => Self::McpCatalog {
                servers: servers.iter().map(Into::into).collect(),
            },
        }
    }
}

#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartBody {
    Received {
        input_ids: Vec<String>,
    },
    Context {
        update: ContextUpdate,
    },
    Text {
        text: String,
    },
    Image {
        media_type: String,
        url: String,
        alt: Option<String>,
    },
    Reasoning {
        text: String,
        #[ts(type = "number")]
        elapsed_seconds: u64,
        finished: bool,
    },
    Tool {
        call_id: String,
        name: String,
        progress: ToolProgress,
    },
    Summary {
        progress: SummaryProgress,
    },
}
#[derive(Clone, Serialize, TS)]
pub struct Part {
    pub id: String,
    #[ts(type = "number")]
    pub position: u64,
    pub durability: PartDurability,
    pub body: PartBody,
}
impl Part {
    pub fn from_view(
        p: &ash_app::PartView,
        session: core::SessionId,
        message: core::MessageId,
    ) -> Self {
        Self {
            id: p.id.to_string(),
            position: p.position,
            durability: p.durability.into(),
            body: match &p.body {
                ash_app::PartContent::Received { input_ids } => PartBody::Received {
                    input_ids: input_ids.iter().map(ToString::to_string).collect(),
                },
                ash_app::PartContent::Context { update } => PartBody::Context {
                    update: update.into(),
                },
                ash_app::PartContent::Text { text } => PartBody::Text { text: text.clone() },
                ash_app::PartContent::Image { media_type, alt } => PartBody::Image {
                    media_type: media_type.clone(),
                    url: attachment_url(session, message, p.id, 0),
                    alt: alt.clone(),
                },
                ash_app::PartContent::Reasoning {
                    text,
                    elapsed_seconds,
                    finished,
                } => PartBody::Reasoning {
                    text: text.clone(),
                    elapsed_seconds: *elapsed_seconds,
                    finished: *finished,
                },
                ash_app::PartContent::Summary { progress } => PartBody::Summary {
                    progress: progress.into(),
                },
                ash_app::PartContent::Tool {
                    call_id,
                    name,
                    progress,
                } => PartBody::Tool {
                    call_id: call_id.to_string(),
                    name: name.clone(),
                    progress: match progress {
                        ash_app::ToolProgressView::Preparing { preview } => {
                            ToolProgress::Preparing {
                                preview: preview.into(),
                            }
                        }
                        ash_app::ToolProgressView::Running { preview } => ToolProgress::Running {
                            preview: preview.into(),
                        },
                        ash_app::ToolProgressView::Finished { preview, result } => {
                            ToolProgress::Finished {
                                preview: preview.into(),
                                result: ToolSummary {
                                    success: result.success,
                                },
                            }
                        }
                    },
                },
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    System,
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Normal,
    Compaction,
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Followup,
    Steer,
    Inject,
}
impl From<core::InputMode> for InputMode {
    fn from(value: core::InputMode) -> Self {
        match value {
            core::InputMode::Followup => Self::Followup,
            core::InputMode::Steer => Self::Steer,
            core::InputMode::Inject => Self::Inject,
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputOrigin {
    User,
    Channel {
        channel_id: String,
        sender: String,
    },
    Agent {
        source: MessageRef,
    },
    AgentFinished {
        execution: MessageRef,
        result: MessageResult,
    },
    RequestCancelled {
        request: MessageRef,
    },
}
impl From<&core::InputOrigin> for InputOrigin {
    fn from(value: &core::InputOrigin) -> Self {
        match value {
            core::InputOrigin::User => Self::User,
            core::InputOrigin::Channel { channel_id, sender } => Self::Channel {
                channel_id: channel_id.clone(),
                sender: sender.clone(),
            },
            core::InputOrigin::Agent { source } => Self::Agent {
                source: source.into(),
            },
            core::InputOrigin::AgentFinished { execution, result } => Self::AgentFinished {
                execution: execution.into(),
                result: result.into(),
            },
            core::InputOrigin::RequestCancelled { request } => Self::RequestCancelled {
                request: request.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessagePhase {
    Working,
    Thinking,
    Compacting,
}
#[derive(Clone, Serialize, TS)]
pub struct UserReceipt {
    pub part_id: String,
    #[ts(type = "number")]
    pub position: u64,
    pub input_ids: Vec<String>,
}
#[derive(Clone, Serialize, TS)]
pub struct MessageOverview {
    pub user_receipts: Vec<UserReceipt>,
    pub outside: Vec<String>,
    #[ts(type = "number")]
    pub process_count: u64,
    #[ts(type = "number")]
    pub tool_count: u64,
    pub copy: Option<ProcessCursor>,
    pub has_output: bool,
    pub phase: MessagePhase,
}
impl From<&ash_app::MessageOverview> for MessageOverview {
    fn from(value: &ash_app::MessageOverview) -> Self {
        Self {
            user_receipts: value
                .user_receipts
                .iter()
                .map(|receipt| UserReceipt {
                    part_id: receipt.part_id.to_string(),
                    position: receipt.position,
                    input_ids: receipt.input_ids.iter().map(ToString::to_string).collect(),
                })
                .collect(),
            outside: value.outside.iter().map(ToString::to_string).collect(),
            process_count: value.process_count,
            tool_count: value.tool_count,
            copy: value.copy.as_ref().map(Into::into),
            has_output: value.has_output,
            phase: match value.phase {
                ash_app::MessagePhase::Working => MessagePhase::Working,
                ash_app::MessagePhase::Thinking => MessagePhase::Thinking,
                ash_app::MessagePhase::Compacting => MessagePhase::Compacting,
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub branch_id: String,
    pub parent_id: Option<String>,
    pub role: Role,
    pub kind: MessageKind,
    pub parts: Vec<Part>,
    pub overview: MessageOverview,
    pub queue_order: Option<String>,
    pub queue: Option<Delivery>,
    pub execution: Option<Execution>,
    pub reply_to: Option<MessageRef>,
    pub mode: Option<InputMode>,
    pub origin: Option<InputOrigin>,
    pub created_at: String,
}
impl From<&ash_app::MessageView> for Message {
    fn from(m: &ash_app::MessageView) -> Self {
        Self {
            id: m.id.to_string(),
            session_id: m.session_id.to_string(),
            branch_id: m.branch_id.to_string(),
            parent_id: m.parent_id.map(|id| id.to_string()),
            role: match m.role() {
                core::Role::User => Role::User,
                core::Role::Assistant => Role::Assistant,
                core::Role::System => Role::System,
            },
            kind: match m.kind() {
                core::MessageKind::Normal => MessageKind::Normal,
                core::MessageKind::Compaction => MessageKind::Compaction,
            },
            parts: m
                .parts
                .iter()
                .map(|part| Part::from_view(part, m.session_id, m.id))
                .collect(),
            overview: (&m.overview).into(),
            queue_order: m.queue_order().map(|o| o.0.to_string()),
            queue: m.delivery().map(Into::into),
            execution: m.execution().map(Into::into),
            reply_to: m.reply_to.as_ref().map(Into::into),
            mode: match &m.state {
                core::MessageState::Input { mode, .. } => Some((*mode).into()),
                _ => None,
            },
            origin: match &m.state {
                core::MessageState::Input { origin, .. } => Some(origin.into()),
                _ => None,
            },
            created_at: m.created_at.clone(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct HistoryRange {
    #[ts(type = "number")]
    pub start_depth: u64,
    pub range_id: String,
    pub branch_id: String,
    pub path_head: Option<String>,
    pub message_ids: Vec<String>,
    pub before: Option<String>,
    pub after: Option<String>,
}
impl From<&ash_app::HistoryRange> for HistoryRange {
    fn from(value: &ash_app::HistoryRange) -> Self {
        Self {
            start_depth: value.start_depth,
            range_id: value.range_id.clone(),
            branch_id: value.branch_id.to_string(),
            path_head: value.path_head.map(|id| id.to_string()),
            message_ids: value.message_ids.iter().map(ToString::to_string).collect(),
            before: value.before.map(|id| id.to_string()),
            after: value.after.map(|id| id.to_string()),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct CommunicationPreview {
    pub id: String,
    pub session_id: String,
    pub source: MessageRef,
    pub queue: Delivery,
    pub created_at: String,
    pub text: String,
}
impl From<&ash_app::CommunicationPreview> for CommunicationPreview {
    fn from(value: &ash_app::CommunicationPreview) -> Self {
        Self {
            id: value.id.to_string(),
            session_id: value.session_id.to_string(),
            source: (&value.source).into(),
            queue: match &value.delivery {
                core::Delivery::Queued => Delivery::Queued,
                core::Delivery::Claimed { by } => Delivery::Claimed { by: by.to_string() },
                core::Delivery::Consumed { by } => Delivery::Consumed { by: by.into() },
                core::Delivery::Withdrawn { at } => Delivery::Withdrawn { at: at.clone() },
            },
            created_at: value.created_at.clone(),
            text: value.text.clone(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct CommunicationPage {
    pub entries: Vec<CommunicationPreview>,
    pub before: Option<String>,
}
impl From<&ash_app::CommunicationPage> for CommunicationPage {
    fn from(value: &ash_app::CommunicationPage) -> Self {
        Self {
            entries: value.entries.iter().map(Into::into).collect(),
            before: value.before.map(|id| id.to_string()),
        }
    }
}
#[derive(Clone, Serialize, serde::Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryPosition {
    Latest,
    Before {
        #[ts(type = "string")]
        message_id: core::MessageId,
    },
    Anchor {
        #[ts(type = "string")]
        message_id: core::MessageId,
    },
    After {
        #[ts(type = "string")]
        message_id: core::MessageId,
    },
}
impl From<HistoryPosition> for ash_app::HistoryPosition {
    fn from(value: HistoryPosition) -> Self {
        match value {
            HistoryPosition::Latest => Self::Latest,
            HistoryPosition::Before { message_id } => Self::Before { message_id },
            HistoryPosition::Anchor { message_id } => Self::Anchor { message_id },
            HistoryPosition::After { message_id } => Self::After { message_id },
        }
    }
}
#[derive(Clone, Serialize, serde::Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ProcessCursor {
    #[ts(type = "string")]
    pub session_id: core::SessionId,
    #[ts(type = "string")]
    pub message_id: core::MessageId,
    #[ts(type = "string")]
    pub part_id: core::PartId,
    #[ts(type = "string | null")]
    pub confirmed_through: Option<core::PartId>,
}
impl From<&ash_app::ProcessCursor> for ProcessCursor {
    fn from(value: &ash_app::ProcessCursor) -> Self {
        Self {
            session_id: value.session_id,
            message_id: value.message_id,
            part_id: value.part_id,
            confirmed_through: value.confirmed_through,
        }
    }
}
impl From<ProcessCursor> for ash_app::ProcessCursor {
    fn from(value: ProcessCursor) -> Self {
        Self {
            session_id: value.session_id,
            message_id: value.message_id,
            part_id: value.part_id,
            confirmed_through: value.confirmed_through,
        }
    }
}
#[derive(Clone, Serialize, serde::Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessPosition {
    Latest,
    Before { cursor: ProcessCursor },
    Anchor { cursor: ProcessCursor },
    After { cursor: ProcessCursor },
}
impl From<ProcessPosition> for ash_app::ProcessPosition {
    fn from(value: ProcessPosition) -> Self {
        match value {
            ProcessPosition::Latest => Self::Latest,
            ProcessPosition::Before { cursor } => Self::Before {
                cursor: cursor.into(),
            },
            ProcessPosition::Anchor { cursor } => Self::Anchor {
                cursor: cursor.into(),
            },
            ProcessPosition::After { cursor } => Self::After {
                cursor: cursor.into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct ProcessRange {
    pub range_id: String,
    pub session_id: String,
    pub message_id: String,
    #[ts(type = "number")]
    pub start: u64,
    #[ts(type = "number")]
    pub end: u64,
    pub before: Option<ProcessCursor>,
    pub after: Option<ProcessCursor>,
}
impl From<&ash_app::ProcessRange> for ProcessRange {
    fn from(value: &ash_app::ProcessRange) -> Self {
        Self {
            range_id: value.range_id.clone(),
            session_id: value.session_id.to_string(),
            message_id: value.message_id.to_string(),
            start: value.start,
            end: value.end,
            before: value.before.as_ref().map(Into::into),
            after: value.after.as_ref().map(Into::into),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadPage {
    Process {
        range: ProcessRange,
        parts: Vec<Part>,
    },
    History {
        range: HistoryRange,
        messages: Vec<Message>,
    },
    Queue {
        range_id: String,
        branch_id: String,
        after: Option<String>,
        messages: Vec<Message>,
        next: Option<String>,
    },
    Communications {
        page: CommunicationPage,
    },
    Message {
        range_id: String,
        message: Box<Message>,
    },
    Error {
        error: ReadError,
    },
}
#[derive(Clone, Serialize, TS)]
pub struct ReadError {
    pub kind: String,
    pub message: String,
    pub message_id: Option<String>,
}
impl From<&ash_app::ReadPage> for ReadPage {
    fn from(value: &ash_app::ReadPage) -> Self {
        match value {
            ash_app::ReadPage::Process { page } => Self::Process {
                range: (&page.range).into(),
                parts: page
                    .parts
                    .iter()
                    .map(|part| Part::from_view(part, page.range.session_id, page.range.message_id))
                    .collect(),
            },
            ash_app::ReadPage::History { range, messages } => Self::History {
                range: range.into(),
                messages: messages
                    .iter()
                    .map(|message| message.as_ref().into())
                    .collect(),
            },
            ash_app::ReadPage::Queue { range_id, page } => Self::Queue {
                range_id: range_id.clone(),
                branch_id: page.branch_id.to_string(),
                after: page.after.map(|order| order.0.to_string()),
                messages: page
                    .messages
                    .iter()
                    .map(|message| message.as_ref().into())
                    .collect(),
                next: page.next.map(|order| order.0.to_string()),
            },
            ash_app::ReadPage::Communications { page } => {
                Self::Communications { page: page.into() }
            }
            ash_app::ReadPage::Message { range_id, message } => Self::Message {
                range_id: range_id.clone(),
                message: Box::new(message.as_ref().into()),
            },
            ash_app::ReadPage::Error { error } => Self::Error {
                error: ReadError {
                    kind: crate::rpc::app_error_kind(error.kind).into(),
                    message: error.message.clone(),
                    message_id: match error.kind {
                        core::AppError::MessageTooLarge { message_id } => {
                            Some(message_id.to_string())
                        }
                        _ => None,
                    },
                },
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Snapshot {
    pub scope: Scope,
    pub projects: Vec<Project>,
    pub sessions: Vec<Session>,
    pub branches: Vec<Branch>,
    pub messages: Vec<Message>,
    pub history: Option<HistoryRange>,
    pub queue_next: Option<String>,
    pub queue_range_id: Option<String>,
    pub communications: CommunicationPage,
}
impl From<&ash_app::Snapshot> for Snapshot {
    fn from(s: &ash_app::Snapshot) -> Self {
        Self {
            scope: match &s.scope {
                ash_app::Scope::Projects => Scope::Projects,
                ash_app::Scope::Project { project_id } => Scope::Project {
                    project_id: project_id.to_string(),
                },
                ash_app::Scope::Session { session_id } => Scope::Session {
                    session_id: session_id.to_string(),
                },
            },
            projects: s.projects.iter().map(Into::into).collect(),
            sessions: s.sessions.iter().map(Into::into).collect(),
            branches: s.branches.iter().map(Into::into).collect(),
            messages: s.messages.iter().map(|m| m.as_ref().into()).collect(),
            history: s.history.as_ref().map(Into::into),
            queue_next: s.queue_next.map(|order| order.0.to_string()),
            queue_range_id: s.queue_range_id.clone(),
            communications: (&s.communications).into(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct BranchChange {
    pub snapshot: Snapshot,
    pub draft: Option<Input>,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartOperation {
    Insert {
        part: Part,
    },
    Replace {
        part: Part,
    },
    Append {
        part_id: String,
        #[ts(type = "number")]
        offset: u64,
        text: String,
    },
    StartTool {
        part_id: String,
        preview: ToolPreview,
    },
    FinishTool {
        preview: ToolPreview,
        part_id: String,
        result: ToolSummary,
    },
    FinishReasoning {
        part_id: String,
        #[ts(type = "number")]
        elapsed_seconds: u64,
    },
    Confirm {
        part_ids: Vec<String>,
    },
    Remove {
        part_ids: Vec<String>,
    },
}
#[derive(Clone, Serialize, TS)]
pub struct MessageUpdate {
    pub session_id: String,
    pub message_id: String,
    pub state: Option<MessageState>,
    pub overview: Option<MessageOverview>,
    pub parts: Vec<Part>,
    pub operations: Vec<PartOperation>,
}
impl From<&ash_app::MessageUpdate> for MessageUpdate {
    fn from(value: &ash_app::MessageUpdate) -> Self {
        use ash_app::PartOperation as Operation;
        Self {
            session_id: value.session_id.to_string(),
            message_id: value.message_id.to_string(),
            state: value.state.as_ref().map(Into::into),
            overview: value.overview.as_ref().map(Into::into),
            parts: value
                .parts
                .iter()
                .map(|part| Part::from_view(part, value.session_id, value.message_id))
                .collect(),
            operations: value
                .operations
                .iter()
                .map(|operation| match operation {
                    Operation::Insert { part } => PartOperation::Insert {
                        part: Part::from_view(part, value.session_id, value.message_id),
                    },
                    Operation::Replace { part } => PartOperation::Replace {
                        part: Part::from_view(part, value.session_id, value.message_id),
                    },
                    Operation::Append {
                        part_id,
                        offset,
                        text,
                    } => PartOperation::Append {
                        part_id: part_id.to_string(),
                        offset: offset.0,
                        text: text.clone(),
                    },
                    Operation::StartTool { part_id, preview } => PartOperation::StartTool {
                        part_id: part_id.to_string(),
                        preview: preview.into(),
                    },
                    Operation::FinishTool {
                        part_id,
                        result,
                        preview,
                    } => PartOperation::FinishTool {
                        preview: preview.into(),
                        part_id: part_id.to_string(),
                        result: ToolSummary {
                            success: result.success,
                        },
                    },
                    Operation::FinishReasoning {
                        part_id,
                        elapsed_seconds,
                    } => PartOperation::FinishReasoning {
                        part_id: part_id.to_string(),
                        elapsed_seconds: *elapsed_seconds,
                    },
                    Operation::Confirm { part_ids } => PartOperation::Confirm {
                        part_ids: part_ids.iter().map(ToString::to_string).collect(),
                    },
                    Operation::Remove { part_ids } => PartOperation::Remove {
                        part_ids: part_ids.iter().map(ToString::to_string).collect(),
                    },
                })
                .collect(),
        }
    }
}
impl From<&ash_app::BranchChange> for BranchChange {
    fn from(c: &ash_app::BranchChange) -> Self {
        Self {
            snapshot: (&c.snapshot).into(),
            draft: c.draft.as_ref().map(Into::into),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Project {
        project: Project,
    },
    Session {
        view: Box<Session>,
    },
    SessionDeleted {
        session_id: String,
    },
    Branch {
        branch: Branch,
    },
    MessageBaseline {
        range_id: String,
        message: Box<Message>,
    },
    Communication {
        preview: CommunicationPreview,
    },
    QueueChanged {
        session_id: String,
    },
    MessageUpdate {
        update: MessageUpdate,
    },
}
impl From<&ash_app::Change> for Change {
    fn from(c: &ash_app::Change) -> Self {
        match c {
            ash_app::Change::MessageUpdate { update } => Self::MessageUpdate {
                update: update.into(),
            },
            ash_app::Change::Project { project } => Self::Project {
                project: project.into(),
            },
            ash_app::Change::Session { view } => Self::Session {
                view: Box::new(view.as_ref().into()),
            },
            ash_app::Change::SessionDeleted { session_id } => Self::SessionDeleted {
                session_id: session_id.to_string(),
            },
            ash_app::Change::Branch { branch } => Self::Branch {
                branch: branch.into(),
            },
            ash_app::Change::MessageBaseline { range_id, message } => Self::MessageBaseline {
                range_id: range_id.clone(),
                message: Box::new(message.as_ref().into()),
            },
            ash_app::Change::Communication { preview } => Self::Communication {
                preview: preview.into(),
            },
            ash_app::Change::QueueChanged { session_id } => Self::QueueChanged {
                session_id: session_id.to_string(),
            },
        }
    }
}
pub(crate) fn typescript() -> String {
    let mut result=String::from("// Generated by cargo run -p ash-web --no-default-features --example export_protocol. Do not edit.\nexport type Json = null | boolean | number | string | Json[] | { [key: string]: Json };\n");
    let config = ts_rs::Config::default();
    for declaration in [
        Content::decl(&config),
        Input::decl(&config),
        Usage::decl(&config),
        MessageResult::decl(&config),
        ModelOption::decl(&config),
        ModelDefaults::decl(&config),
        Models::decl(&config),
        Project::decl(&config),
        Scope::decl(&config),
        Origin::decl(&config),
        Session::decl(&config),
        StepPreview::decl(&config),
        StepPreviewBody::decl(&config),
        StepPhase::decl(&config),
        Branch::decl(&config),
        MessageRef::decl(&config),
        PartRef::decl(&config),
        Delivery::decl(&config),
        Execution::decl(&config),
        ResultContent::decl(&config),
        ResultInput::decl(&config),
        ToolResult::decl(&config),
        ToolProgress::decl(&config),
        ToolPreview::decl(&config),
        ToolResource::decl(&config),
        LineChanges::decl(&config),
        ToolSummary::decl(&config),
        PartDurability::decl(&config),
        ToolResultResponse::decl(&config),
        ToolInputResponse::decl(&config),
        HistoryRange::decl(&config),
        CommunicationPreview::decl(&config),
        CommunicationPage::decl(&config),
        HistoryPosition::decl(&config),
        ProcessCursor::decl(&config),
        ProcessPosition::decl(&config),
        ProcessRange::decl(&config),
        ReadPage::decl(&config),
        ReadError::decl(&config),
        SummaryProgress::decl(&config),
        InstructionFile::decl(&config),
        CatalogEntry::decl(&config),
        SkillEntry::decl(&config),
        ActiveSkill::decl(&config),
        McpServerListing::decl(&config),
        EnvironmentContext::decl(&config),
        ContextUpdate::decl(&config),
        PartBody::decl(&config),
        Part::decl(&config),
        Role::decl(&config),
        MessageKind::decl(&config),
        Message::decl(&config),
        UserReceipt::decl(&config),
        MessageOverview::decl(&config),
        MessagePhase::decl(&config),
        Terminal::decl(&config),
        Snapshot::decl(&config),
        BranchChange::decl(&config),
        Change::decl(&config),
        InputMode::decl(&config),
        InputOrigin::decl(&config),
        MessageState::decl(&config),
        DebugMessage::decl(&config),
        DebugPage::decl(&config),
        MessageUpdate::decl(&config),
        PartOperation::decl(&config),
    ] {
        result.push_str("export ");
        result.push_str(&declaration);
        result.push('\n');
    }
    result
}

#[derive(Clone, Serialize, TS)]
pub struct ToolPreview {
    pub description: String,
    pub resource: Option<ToolResource>,
    pub changes: Option<LineChanges>,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResource {
    File {
        path: String,
        line: Option<f64>,
        limit: Option<f64>,
        read: bool,
    },
    Edit {
        path: String,
    },
    Url {
        url: String,
    },
    Session {
        session_id: String,
    },
}
#[derive(Clone, Serialize, TS)]
pub struct LineChanges {
    pub additions: f64,
    pub deletions: f64,
}
impl From<&core::ToolPreview> for ToolPreview {
    fn from(value: &core::ToolPreview) -> Self {
        Self {
            description: value.description.clone(),
            changes: value.changes.map(|c| LineChanges {
                additions: c.additions as f64,
                deletions: c.deletions as f64,
            }),
            resource: value.resource.as_ref().map(|r| match r {
                core::ToolResource::File {
                    path,
                    line,
                    limit,
                    read,
                } => ToolResource::File {
                    path: path.clone(),
                    line: line.map(|n| n as f64),
                    limit: limit.map(|n| n as f64),
                    read: *read,
                },
                core::ToolResource::Edit { path } => ToolResource::Edit { path: path.clone() },
                core::ToolResource::Url { url } => ToolResource::Url { url: url.clone() },
                core::ToolResource::Session { session_id } => ToolResource::Session {
                    session_id: session_id.to_string(),
                },
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use ash_core::{
        Branch, BranchId, Message, MessageId, MessageResult, QueueOrder, SessionId, Usage,
    };

    #[test]
    fn channel_origin_exposes_its_trusted_source() {
        let origin = super::InputOrigin::from(&ash_core::InputOrigin::Channel {
            channel_id: "feishu-main".into(),
            sender: "ou_sender".into(),
        });
        assert_eq!(
            serde_json::to_value(origin).unwrap(),
            serde_json::json!({
                "kind": "channel",
                "channel_id": "feishu-main",
                "sender": "ou_sender"
            })
        );
    }

    #[test]
    fn preserved_history_is_exposed_without_execution_semantics() {
        let dto = super::MessageResult::from(&MessageResult::Preserved);
        assert_eq!(
            serde_json::to_value(dto).unwrap(),
            serde_json::json!({"kind":"preserved"})
        );
    }

    #[test]
    fn prompt_context_updates_expose_typed_sections_and_recorded_environment() {
        let updates = [
            ash_core::ContextUpdate::Section {
                source: "profile".into(),
                key: "rules".into(),
                text: None,
            },
            ash_core::ContextUpdate::Environment {
                environment: ash_core::EnvironmentContext {
                    cwd: "/historical/workspace".into(),
                    date: "2025-01-02".into(),
                    utc_offset: "-05:00".into(),
                    os: "linux".into(),
                    arch: "aarch64".into(),
                },
            },
        ];
        let dto: Vec<_> = updates.iter().map(super::ContextUpdate::from).collect();
        insta::assert_json_snapshot!(dto, @r#"
        [
          {
            "kind": "section",
            "source": "profile",
            "key": "rules",
            "text": null
          },
          {
            "kind": "environment",
            "environment": {
              "cwd": "/historical/workspace",
              "date": "2025-01-02",
              "utc_offset": "-05:00",
              "os": "linux",
              "arch": "aarch64"
            }
          }
        ]
        "#);
    }

    #[test]
    fn message_hides_context_baselines_but_keeps_context_updates() {
        let update = ash_core::ContextUpdate::Instructions { files: Vec::new() };
        let mut message = Message::input(
            MessageId::new(),
            SessionId::new(),
            BranchId::new(),
            "question".into(),
            QueueOrder(1),
            String::new(),
        );
        message.parts = vec![
            ash_core::Part::new(ash_core::PartBody::ContextBaseline {
                values: vec![update.clone().into()],
                system: "frozen system".into(),
            }),
            ash_core::Part::new(ash_core::PartBody::ResponseEnd { budget: None }),
            ash_core::Part::new(ash_core::PartBody::ContinuationReset),
            ash_core::Part::new(ash_core::PartBody::Context {
                update: update.into(),
            }),
        ];
        let json = serde_json::to_value(super::Message::from(&ash_app::MessageView::new(&message)))
            .unwrap();
        assert_eq!(json["parts"].as_array().unwrap().len(), 1);
        assert_eq!(json["parts"][0]["body"]["kind"], "context");
        assert_eq!(json["parts"][0]["body"]["update"]["kind"], "instructions");
    }

    #[test]
    fn internal_response_markers_do_not_hide_the_final_answer_or_count_as_process() {
        let session = SessionId::new();
        let branch_id = BranchId::new();
        let mut branch = Branch::root(branch_id, session);
        let mut input = Message::input(
            MessageId::new(),
            session,
            branch_id,
            "question".into(),
            QueueOrder(1),
            String::new(),
        );
        let mut assistant = branch
            .claim(&mut input, MessageId::new(), String::new())
            .unwrap();
        let answer = ash_core::Part::text("final answer");
        assistant
            .confirm(
                vec![
                    answer.clone(),
                    ash_core::Part::new(ash_core::PartBody::ResponseEnd { budget: None }),
                    ash_core::Part::new(ash_core::PartBody::ContinuationReset),
                ],
                Usage::default(),
            )
            .unwrap();
        assistant
            .finish(MessageResult::Yielded, "later".into(), Usage::default())
            .unwrap();
        let view = ash_app::MessageView::new(&assistant);
        assert_eq!(view.overview.process_count, 0);
        assert_eq!(view.overview.outside, vec![answer.id]);
        assert_eq!(view.overview.copy.as_ref().unwrap().part_id, answer.id);
        let dto = serde_json::to_value(super::Message::from(&view)).unwrap();
        assert_eq!(dto["parts"].as_array().unwrap().len(), 1);
        assert_eq!(
            dto["parts"][0]["body"],
            serde_json::json!({"kind": "text", "text": "final answer"})
        );
    }

    #[test]
    fn message_snapshots_have_no_execution_file_changes() {
        let session_id = SessionId::new();
        let mut message = Message::input(
            MessageId::new(),
            session_id,
            BranchId::new(),
            "question".into(),
            QueueOrder(1),
            String::new(),
        );
        let mut branch = Branch::root(message.branch_id, session_id);
        let mut assistant = branch
            .claim(&mut message, MessageId::new(), String::new())
            .unwrap();
        assistant
            .finish(
                MessageResult::Yielded,
                "2026-10-23T00:00:01Z".into(),
                Usage::default(),
            )
            .unwrap();
        let json =
            serde_json::to_value(super::Message::from(&ash_app::MessageView::new(&assistant)))
                .unwrap();
        assert!(json.get("changes").is_none());
        let user = serde_json::to_value(super::Message::from(&ash_app::MessageView::new(&message)))
            .unwrap();
        assert!(user.get("changes").is_none());
    }
}
