//! Public protocol projections. Private provider continuation and prompts never cross this boundary.
use ash_core as core;
use base64::Engine;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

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
                            .map_err(|e| core::AshError::Config(e.to_string()))?;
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
                    .map_err(|e| core::AshError::Config(format!("invalid project id: {e}")))?,
            },
            Scope::Session { session_id } => Self::Session {
                session_id: session_id
                    .parse()
                    .map_err(|e| core::AshError::Config(format!("invalid session id: {e}")))?,
            },
        })
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Origin {
    pub session_id: String,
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
    pub last_result: Option<MessageResult>,
    pub queued: usize,
    pub dispatch_enabled: bool,
    pub stopping: bool,
    pub usage: Usage,
    pub current_step: Option<Part>,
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
            last_result: v.last_result.as_ref().map(Into::into),
            queued: v.queued,
            dispatch_enabled: v.dispatch_enabled,
            stopping: v.stopping,
            usage: v.usage.into(),
            current_step: v.current_step.as_ref().and_then(Part::from_core),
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
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Delivery {
    Queued,
    Claimed { by: String },
    Consumed { by: MessageRef },
    Withdrawn { at: String },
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
#[derive(Clone, Serialize, TS)]
pub struct ReceivedInput {
    pub message_id: String,
    pub session_id: String,
    pub input: Input,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolResult {
    Ok {
        text: String,
        attachments: Vec<Content>,
        messages: Vec<ReceivedInput>,
    },
    Error {
        error: String,
    },
}
impl From<&Result<core::ToolOutput, String>> for ToolResult {
    fn from(r: &Result<core::ToolOutput, String>) -> Self {
        match r {
            Ok(o) => Self::Ok {
                text: o.text.clone(),
                attachments: Input::from(&core::Input {
                    content: o.attachments.clone(),
                })
                .content,
                messages: o
                    .messages
                    .iter()
                    .map(|m| ReceivedInput {
                        message_id: m.message_id.to_string(),
                        session_id: m.session_id.to_string(),
                        input: (&m.input).into(),
                    })
                    .collect(),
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
        input_text: String,
    },
    Running {
        #[ts(type = "Json")]
        input: serde_json::Value,
    },
    Finished {
        #[ts(type = "Json")]
        input: serde_json::Value,
        result: ToolResult,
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
                elapsed_seconds,
                ..
            } => Self::Finished {
                text: text.clone(),
                covered_through: covered_through.to_string(),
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
pub struct AgentSummary {
    pub session_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub running: bool,
    pub queued: usize,
}

#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContextUpdate {
    Instructions { files: Vec<InstructionFile> },
    SkillCatalog { entries: Vec<SkillEntry> },
    ActiveSkill { skill: Option<ActiveSkill> },
    McpCatalog { servers: Vec<McpServerListing> },
    Agents { agents: Vec<AgentSummary> },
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

impl From<&core::AgentSummary> for AgentSummary {
    fn from(value: &core::AgentSummary) -> Self {
        Self {
            session_id: value.session_id.to_string(),
            parent_id: value.parent_id.map(|id| id.to_string()),
            name: value.name.clone(),
            running: value.running,
            queued: value.queued,
        }
    }
}

impl From<&core::ContextUpdate> for ContextUpdate {
    fn from(value: &core::ContextUpdate) -> Self {
        match value {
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
            core::ContextUpdate::Agents { agents } => Self::Agents {
                agents: agents.iter().map(Into::into).collect(),
            },
        }
    }
}

#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PartBody {
    Context {
        update: ContextUpdate,
    },
    Text {
        text: String,
    },
    Image {
        media_type: String,
        data: String,
        alt: Option<String>,
    },
    Reasoning {
        text: String,
        #[ts(type = "number")]
        elapsed_seconds: u64,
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
    pub body: PartBody,
}
impl Part {
    pub fn from_core(p: &core::Part) -> Option<Self> {
        Some(Self {
            id: p.id.to_string(),
            body: match &p.body {
                core::PartBody::ContextBaseline { .. } => return None,
                core::PartBody::Context { update } => PartBody::Context {
                    update: update.into(),
                },
                core::PartBody::Text { text } => PartBody::Text { text: text.clone() },
                core::PartBody::Image {
                    media_type,
                    data,
                    alt,
                } => PartBody::Image {
                    media_type: media_type.clone(),
                    data: base64::engine::general_purpose::STANDARD.encode(data),
                    alt: alt.clone(),
                },
                core::PartBody::Reasoning {
                    text,
                    elapsed_seconds,
                } => PartBody::Reasoning {
                    text: text.clone(),
                    elapsed_seconds: *elapsed_seconds,
                },
                core::PartBody::Summary { progress } => PartBody::Summary {
                    progress: progress.into(),
                },
                core::PartBody::Tool {
                    call_id,
                    name,
                    progress,
                } => PartBody::Tool {
                    call_id: call_id.to_string(),
                    name: name.clone(),
                    progress: match progress {
                        core::ToolProgress::Preparing { input_text } => ToolProgress::Preparing {
                            input_text: input_text.clone(),
                        },
                        core::ToolProgress::Running { input } => ToolProgress::Running {
                            input: input.clone(),
                        },
                        core::ToolProgress::Finished { input, result } => ToolProgress::Finished {
                            input: input.clone(),
                            result: result.into(),
                        },
                    },
                },
            },
        })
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
pub enum FileChangeStatus {
    Added,
    Deleted,
    Modified,
}
impl From<core::FileChangeStatus> for FileChangeStatus {
    fn from(status: core::FileChangeStatus) -> Self {
        match status {
            core::FileChangeStatus::Added => Self::Added,
            core::FileChangeStatus::Deleted => Self::Deleted,
            core::FileChangeStatus::Modified => Self::Modified,
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct FileChange {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub previous_path: Option<String>,
    pub status: FileChangeStatus,
    pub stats: FileChangeStats,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileChangeStats {
    Lines {
        #[ts(type = "number")]
        added: u64,
        #[ts(type = "number")]
        deleted: u64,
    },
    Binary,
    Oversized,
    Unavailable,
}
impl From<core::FileChangeStats> for FileChangeStats {
    fn from(stats: core::FileChangeStats) -> Self {
        match stats {
            core::FileChangeStats::Lines { added, deleted } => Self::Lines { added, deleted },
            core::FileChangeStats::Binary => Self::Binary,
            core::FileChangeStats::Oversized => Self::Oversized,
            core::FileChangeStats::Unavailable => Self::Unavailable,
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct FileChanges {
    #[ts(type = "number")]
    pub added: u64,
    #[ts(type = "number")]
    pub deleted: u64,
    #[ts(type = "number")]
    pub total: u64,
    pub files: Vec<FileChange>,
}
#[derive(Clone, Serialize, TS)]
pub struct FileChangePatch {
    pub patch: Option<String>,
}
impl From<&core::FileChanges> for FileChanges {
    fn from(changes: &core::FileChanges) -> Self {
        Self {
            added: changes.added,
            deleted: changes.deleted,
            total: changes.total,
            files: changes.files.iter().map(Into::into).collect(),
        }
    }
}
impl From<&core::FileChange> for FileChange {
    fn from(change: &core::FileChange) -> Self {
        Self {
            path: change.path.clone(),
            previous_path: change.previous_path.clone(),
            status: change.status.into(),
            stats: change.stats.into(),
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
    pub queue_order: Option<String>,
    pub queue: Option<Delivery>,
    pub execution: Option<Execution>,
    pub reply_to: Option<MessageRef>,
    pub source: Option<MessageRef>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub changes: Option<FileChanges>,
}
impl From<&core::Message> for Message {
    fn from(m: &core::Message) -> Self {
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
            parts: m.parts.iter().filter_map(Part::from_core).collect(),
            queue_order: m.queue_order().map(|o| o.0.to_string()),
            queue: m.delivery().map(|q| match q {
                core::Delivery::Queued => Delivery::Queued,
                core::Delivery::Claimed { by } => Delivery::Claimed { by: by.to_string() },
                core::Delivery::Consumed { by } => Delivery::Consumed { by: by.into() },
                core::Delivery::Withdrawn { at } => Delivery::Withdrawn { at: at.clone() },
            }),
            execution: m.execution().map(|e| match e {
                core::MessageExecution::Running { started_at, usage } => Execution::Running {
                    started_at: started_at.clone(),
                    usage: (*usage).into(),
                },
                core::MessageExecution::Finished {
                    started_at,
                    finished_at,
                    result,
                    usage,
                } => Execution::Finished {
                    started_at: started_at.clone(),
                    finished_at: finished_at.clone(),
                    result: result.into(),
                    usage: (*usage).into(),
                },
            }),
            reply_to: m.reply_to.as_ref().map(Into::into),
            source: m.source.as_ref().map(Into::into),
            created_at: m.created_at.clone(),
            changes: match m.role() {
                core::Role::Assistant => m.changes.as_ref().map(Into::into),
                core::Role::User | core::Role::System => None,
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
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct BranchChange {
    pub snapshot: Snapshot,
    pub draft: Option<Input>,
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
    Project { project: Project },
    Preferences { model: String },
    Session { view: Box<Session> },
    SessionDeleted { session_id: String },
    Branch { branch: Branch },
    MessageUpsert { message: Box<Message> },
}
impl From<&ash_app::Change> for Change {
    fn from(c: &ash_app::Change) -> Self {
        match c {
            ash_app::Change::Project { project } => Self::Project {
                project: project.into(),
            },
            ash_app::Change::Preferences { model } => Self::Preferences {
                model: model.clone(),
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
            ash_app::Change::MessageUpsert { message } => Self::MessageUpsert {
                message: Box::new(message.as_ref().into()),
            },
        }
    }
}
pub(crate) fn typescript() -> String {
    let mut result=String::from("// Generated by cargo run -p ash-web --example export_protocol. Do not edit.\nexport type Json = null | boolean | number | string | Json[] | { [key: string]: Json };\n");
    let config = ts_rs::Config::default();
    for declaration in [
        Content::decl(&config),
        Input::decl(&config),
        Usage::decl(&config),
        MessageResult::decl(&config),
        ModelOption::decl(&config),
        Models::decl(&config),
        Project::decl(&config),
        Scope::decl(&config),
        Origin::decl(&config),
        Session::decl(&config),
        Branch::decl(&config),
        MessageRef::decl(&config),
        Delivery::decl(&config),
        Execution::decl(&config),
        ReceivedInput::decl(&config),
        ToolResult::decl(&config),
        ToolProgress::decl(&config),
        SummaryProgress::decl(&config),
        InstructionFile::decl(&config),
        CatalogEntry::decl(&config),
        SkillEntry::decl(&config),
        ActiveSkill::decl(&config),
        McpServerListing::decl(&config),
        AgentSummary::decl(&config),
        ContextUpdate::decl(&config),
        PartBody::decl(&config),
        Part::decl(&config),
        Role::decl(&config),
        MessageKind::decl(&config),
        FileChangeStatus::decl(&config),
        FileChangeStats::decl(&config),
        FileChange::decl(&config),
        FileChanges::decl(&config),
        FileChangePatch::decl(&config),
        Message::decl(&config),
        Snapshot::decl(&config),
        BranchChange::decl(&config),
        Change::decl(&config),
    ] {
        result.push_str("export ");
        result.push_str(&declaration);
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use ash_core::{
        Branch, BranchId, FileChange, FileChangeStatus, FileChanges, Message, MessageId,
        MessageResult, QueueOrder, SessionId, Usage,
    };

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
                values: vec![update.clone()],
            }),
            ash_core::Part::new(ash_core::PartBody::Context { update }),
        ];
        let json = serde_json::to_value(super::Message::from(&message)).unwrap();
        assert_eq!(json["parts"].as_array().unwrap().len(), 1);
        assert_eq!(json["parts"][0]["body"]["kind"], "context");
        assert_eq!(json["parts"][0]["body"]["update"]["kind"], "instructions");
    }

    #[test]
    fn assistant_snapshot_has_totals_without_patch() {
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
        assistant.changes = FileChanges::summarize(
            vec![FileChange {
                path: "a.txt".into(),
                previous_path: None,
                status: FileChangeStatus::Modified,
                stats: ash_core::FileChangeStats::Binary,
            }],
            500,
        );
        let json = serde_json::to_value(super::Message::from(&assistant)).unwrap();
        assert_eq!(json["changes"]["total"], 1);
        assert_eq!(json["changes"]["files"][0]["path"], "a.txt");
        assert!(json["changes"]["files"][0].get("patch").is_none());
        assert_eq!(
            json["changes"]["files"][0]["stats"],
            serde_json::json!({"kind": "binary"})
        );
        let user = serde_json::to_value(super::Message::from(&message)).unwrap();
        assert!(user.get("changes").is_none());
    }
}
