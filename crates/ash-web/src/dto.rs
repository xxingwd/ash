//! Public protocol projections. Private provider continuation and prompts never cross this boundary.
mod goal_driver;
mod goals;
mod read;
pub use ash_app::{
    ModelDefaults, ModelList as Models, ModelOption, StepPhase, StepPreview, StepPreviewBody,
};
use ash_core as core;
use base64::Engine;
pub use goal_driver::{GoalContinuation, GoalContinuationStatus, GoalDisarmReason, GoalPolicy};
pub use goals::{Goal, GoalRecord, GoalState};
pub use read::{
    DebugTurn, DebugTurnPage, HistoryPage, HistoryWindow, InvocationRef, ItemDetail,
    ItemDetailBody, ItemDurability, ItemOverview, ItemPage, ItemPhase, ItemPreview, ItemRange,
    ItemRef, ItemSummary, MessageContentView, MessageSource, MessageSourcePreview, QueuePage,
    Reference, ReferencePreview, StatsCoverage, StopReasonPreview, Submission, TimelinePage,
    TimelineRow, TurnKind, TurnRef, TurnResultPreview, TurnState, TurnStats, TurnView,
};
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
impl From<&core::Content> for Content {
    fn from(value: &core::Content) -> Self {
        match value {
            core::Content::Text(text) => Self::Text { text: text.clone() },
            core::Content::Image { media_type, data } => Self::Image {
                media_type: media_type.clone(),
                data: base64::engine::general_purpose::STANDARD.encode(data),
            },
        }
    }
}
impl From<&core::Input> for Input {
    fn from(v: &core::Input) -> Self {
        Self {
            content: v.content.iter().map(Into::into).collect(),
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
pub enum TurnResult {
    Yielded,
    Stopped { reason: String },
    Cancelled,
    Interrupted,
    Truncated,
    Failed { error: String },
}
impl From<&core::TurnResult> for TurnResult {
    fn from(value: &core::TurnResult) -> Self {
        match value {
            core::TurnResult::Yielded => Self::Yielded,
            core::TurnResult::Stopped(reason) => Self::Stopped {
                reason: match reason {
                    core::StopReason::EndTurn => "end_turn".into(),
                    core::StopReason::MaxTokens => "max_tokens".into(),
                    core::StopReason::Other(value) => value.clone(),
                },
            },
            core::TurnResult::Cancelled => Self::Cancelled,
            core::TurnResult::Interrupted => Self::Interrupted,
            core::TurnResult::Truncated => Self::Truncated,
            core::TurnResult::Failed(error) => Self::Failed {
                error: error.clone(),
            },
        }
    }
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
impl From<&ash_app::Scope> for Scope {
    fn from(scope: &ash_app::Scope) -> Self {
        match scope {
            ash_app::Scope::Projects => Self::Projects,
            ash_app::Scope::Project { project_id } => Self::Project {
                project_id: project_id.to_string(),
            },
            ash_app::Scope::Session { session_id } => Self::Session {
                session_id: session_id.to_string(),
            },
        }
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
    pub workspace_id: String,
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
    pub active_turn_id: Option<String>,
    pub active_started_at: Option<String>,
    pub last_result: Option<TurnResult>,
    pub queued: usize,
    pub dispatch_enabled: bool,
    pub bot_enabled: Option<bool>,
    pub stopping: bool,
    pub usage: Usage,
    pub current_step: Option<StepPreview>,
    pub child_count: u32,
}
impl From<&ash_app::SessionView> for Session {
    fn from(v: &ash_app::SessionView) -> Self {
        let s = &v.session;
        Self {
            id: s.id.to_string(),
            project_id: s.project_id.to_string(),
            workspace_id: v.workspace_id.to_string(),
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
            active_turn_id: v.active_turn_id.map(|id| id.to_string()),
            active_started_at: v.active_started_at.clone(),
            last_result: v.last_result.as_ref().map(Into::into),
            queued: v.queued,
            dispatch_enabled: v.dispatch_enabled,
            bot_enabled: v.bot_enabled,
            stopping: v.stopping,
            usage: v.usage.into(),
            current_step: v.current_step.clone(),
            child_count: v.child_count,
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnCursor {
    EndOfTurn { turn_id: String },
    ThroughItem { turn_id: String, item_id: String },
}
impl From<core::TurnCursor> for TurnCursor {
    fn from(cursor: core::TurnCursor) -> Self {
        match cursor {
            core::TurnCursor::EndOfTurn { turn_id } => Self::EndOfTurn {
                turn_id: turn_id.to_string(),
            },
            core::TurnCursor::ThroughItem { turn_id, item_id } => Self::ThroughItem {
                turn_id: turn_id.to_string(),
                item_id: item_id.to_string(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnHead {
    Running { turn_id: String },
    Fixed { cursor: TurnCursor },
}
impl From<&core::TurnHead> for TurnHead {
    fn from(head: &core::TurnHead) -> Self {
        match head {
            core::TurnHead::Running { turn_id } => Self::Running {
                turn_id: turn_id.to_string(),
            },
            core::TurnHead::Fixed { cursor } => Self::Fixed {
                cursor: (*cursor).into(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Branch {
    pub id: String,
    pub session_id: String,
    pub fork: Option<TurnCursor>,
    pub head: Option<TurnHead>,
}
impl From<&ash_app::BranchView> for Branch {
    fn from(b: &ash_app::BranchView) -> Self {
        Self {
            id: b.id.to_string(),
            session_id: b.session_id.to_string(),
            fork: b.fork.map(Into::into),
            head: b.head.as_ref().map(Into::into),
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
pub struct BranchChange {
    pub session: Session,
    pub branches: Vec<Branch>,
    pub draft: Option<Input>,
}
impl From<&ash_app::BranchChange> for BranchChange {
    fn from(c: &ash_app::BranchChange) -> Self {
        Self {
            session: (&c.session).into(),
            branches: c.branches.iter().map(Into::into).collect(),
            draft: c.draft.as_ref().map(Into::into),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    ProjectChanged {
        project_id: String,
    },
    ProjectsChanged,
    ArchivesChanged,
    SessionChanged {
        session_id: String,
    },
    SessionsChanged {
        project_id: String,
    },
    SessionDeleted {
        session_id: String,
    },
    BranchesChanged {
        session_id: String,
    },
    HistoryChanged {
        session_id: String,
    },
    QueueChanged {
        session_id: String,
    },
    TurnChanged {
        session_id: String,
        turn_id: String,
    },
    TimelineChanged {
        session_id: String,
        turn_id: String,
    },
    ItemsChanged {
        session_id: String,
        turn_id: String,
        item_ids: Vec<String>,
    },
    ItemsRemoved {
        session_id: String,
        turn_id: String,
        item_ids: Vec<String>,
    },
}
impl From<&ash_app::Change> for Change {
    fn from(value: &ash_app::Change) -> Self {
        match value {
            ash_app::Change::ProjectChanged { project_id } => Self::ProjectChanged {
                project_id: project_id.to_string(),
            },
            ash_app::Change::ProjectsChanged => Self::ProjectsChanged,
            ash_app::Change::ArchivesChanged => Self::ArchivesChanged,
            ash_app::Change::SessionChanged { session_id } => Self::SessionChanged {
                session_id: session_id.to_string(),
            },
            ash_app::Change::SessionsChanged { project_id } => Self::SessionsChanged {
                project_id: project_id.to_string(),
            },
            ash_app::Change::SessionDeleted { session_id } => Self::SessionDeleted {
                session_id: session_id.to_string(),
            },
            ash_app::Change::BranchesChanged { session_id } => Self::BranchesChanged {
                session_id: session_id.to_string(),
            },
            ash_app::Change::HistoryChanged { session_id } => Self::HistoryChanged {
                session_id: session_id.to_string(),
            },
            ash_app::Change::QueueChanged { session_id } => Self::QueueChanged {
                session_id: session_id.to_string(),
            },
            ash_app::Change::TurnChanged {
                session_id,
                turn_id,
            } => Self::TurnChanged {
                session_id: session_id.to_string(),
                turn_id: turn_id.to_string(),
            },
            ash_app::Change::TimelineChanged {
                session_id,
                turn_id,
            } => Self::TimelineChanged {
                session_id: session_id.to_string(),
                turn_id: turn_id.to_string(),
            },
            ash_app::Change::ItemsChanged {
                session_id,
                turn_id,
                item_ids,
            } => Self::ItemsChanged {
                session_id: session_id.to_string(),
                turn_id: turn_id.to_string(),
                item_ids: item_ids.iter().map(ToString::to_string).collect(),
            },
            ash_app::Change::ItemsRemoved {
                session_id,
                turn_id,
                item_ids,
            } => Self::ItemsRemoved {
                session_id: session_id.to_string(),
                turn_id: turn_id.to_string(),
                item_ids: item_ids.iter().map(ToString::to_string).collect(),
            },
        }
    }
}
pub(crate) fn typescript() -> String {
    use crate::rpc::{
        DebugItemDetailParams, DebugItemsParams, DebugTurnsParams, GroupItemsParams, HistoryParams,
        ItemDetailParams, ItemOverviewsParams, QueueParams, TimelineParams,
    };
    let mut result=String::from("// Generated by cargo run -p ash-web --no-default-features --example export_protocol. Do not edit.\nexport type Json = null | boolean | number | string | Json[] | { [key: string]: Json };\n");
    let config = ts_rs::Config::default();
    for declaration in [
        Content::decl(&config),
        Input::decl(&config),
        Usage::decl(&config),
        TurnResult::decl(&config),
        ModelOption::decl(&config),
        ModelDefaults::decl(&config),
        Models::decl(&config),
        Project::decl(&config),
        Scope::decl(&config),
        Origin::decl(&config),
        Session::decl(&config),
        GoalRecord::decl(&config),
        GoalPolicy::decl(&config),
        GoalContinuation::decl(&config),
        GoalContinuationStatus::decl(&config),
        GoalDisarmReason::decl(&config),
        Goal::decl(&config),
        GoalState::decl(&config),
        StepPreview::decl(&config),
        StepPreviewBody::decl(&config),
        StepPhase::decl(&config),
        TurnCursor::decl(&config),
        TurnHead::decl(&config),
        TurnRef::decl(&config),
        ItemRef::decl(&config),
        InvocationRef::decl(&config),
        Reference::decl(&config),
        ReferencePreview::decl(&config),
        StopReasonPreview::decl(&config),
        TurnResultPreview::decl(&config),
        MessageSource::decl(&config),
        MessageSourcePreview::decl(&config),
        Submission::decl(&config),
        MessageContentView::decl(&config),
        ItemPhase::decl(&config),
        ItemPreview::decl(&config),
        ItemDurability::decl(&config),
        ItemOverview::decl(&config),
        TurnKind::decl(&config),
        TurnState::decl(&config),
        StatsCoverage::decl(&config),
        TurnStats::decl(&config),
        TurnView::decl(&config),
        ash_app::ItemCursor::decl(&config),
        ItemRange::decl(&config),
        // Directory and group queries expose the same cursor range.
        "type TimelineRange = ItemRange;".into(),
        ash_app::GroupToolPreview::decl(&config),
        TimelineRow::decl(&config),
        TimelinePage::decl(&config),
        ItemSummary::decl(&config),
        ItemDetailBody::decl(&config),
        ItemDetail::decl(&config),
        DebugTurn::decl(&config),
        DebugTurnPage::decl(&config),
        HistoryWindow::decl(&config),
        HistoryPage::decl(&config),
        ItemPage::decl(&config),
        QueuePage::decl(&config),
        ash_app::HistoryPosition::decl(&config),
        ash_app::ItemPosition::decl(&config),
        ash_app::ItemGroup::decl(&config),
        DebugTurnsParams::decl(&config),
        DebugItemsParams::decl(&config),
        DebugItemDetailParams::decl(&config),
        HistoryParams::decl(&config),
        QueueParams::decl(&config),
        TimelineParams::decl(&config),
        GroupItemsParams::decl(&config),
        ItemDetailParams::decl(&config),
        ItemOverviewsParams::decl(&config),
        Branch::decl(&config),
        ToolResource::decl(&config),
        InstructionFile::decl(&config),
        CatalogEntry::decl(&config),
        SkillEntry::decl(&config),
        ActiveSkill::decl(&config),
        McpServerListing::decl(&config),
        EnvironmentContext::decl(&config),
        ContextUpdate::decl(&config),
        Terminal::decl(&config),
        BranchChange::decl(&config),
        Change::decl(&config),
        InputMode::decl(&config),
    ] {
        result.push_str("export ");
        result.push_str(&declaration);
        result.push('\n');
    }
    result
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
impl From<&core::ToolResource> for ToolResource {
    fn from(resource: &core::ToolResource) -> Self {
        match resource {
            core::ToolResource::File {
                path,
                line,
                limit,
                read,
            } => Self::File {
                path: path.clone(),
                line: line.map(|n| n as f64),
                limit: limit.map(|n| n as f64),
                read: *read,
            },
            core::ToolResource::Edit { path } => Self::Edit { path: path.clone() },
            core::ToolResource::Url { url } => Self::Url { url: url.clone() },
            core::ToolResource::Session { session_id } => Self::Session {
                session_id: session_id.to_string(),
            },
        }
    }
}
#[cfg(test)]
mod tests {
    use ash_core::{ItemId, TurnId};

    fn detail(body: ash_app::ItemDetailBody) -> ash_app::ItemDetail {
        ash_app::ItemDetail {
            id: "00000000-0000-0000-0000-000000000001"
                .parse::<ItemId>()
                .unwrap(),
            turn_id: "00000000-0000-0000-0000-000000000002"
                .parse::<TurnId>()
                .unwrap(),
            position: 3,
            durability: ash_app::ItemDurability::Confirmed,
            body,
        }
    }

    #[test]
    fn content_translation_preserves_mixed_input_and_tool_attachment_order() {
        let input = ash_core::Input {
            content: vec![
                ash_core::Content::Text("before".into()),
                ash_core::Content::Image {
                    media_type: "image/png".into(),
                    data: vec![0, 1, 255].into(),
                },
                ash_core::Content::Text("after".into()),
                ash_core::Content::Image {
                    media_type: "image/jpeg".into(),
                    data: vec![2, 3].into(),
                },
            ],
        };
        let wire = super::Input::from(&input);
        assert_eq!(
            serde_json::to_value(&wire).unwrap(),
            serde_json::json!({"content":[
                {"kind":"text","text":"before"}, {"kind":"image","media_type":"image/png","data":"AAH/"},
                {"kind":"text","text":"after"}, {"kind":"image","media_type":"image/jpeg","data":"AgM="}
            ]})
        );
        assert_eq!(ash_core::Input::try_from(wire).unwrap(), input);
        // Item detail carries public result metadata; images are addressed separately.
        let result = serde_json::to_value(Ok::<_, String>(ash_core::ToolOutput::with_attachments(
            "tool",
            vec![
                ash_core::Content::Text("before".into()),
                ash_core::Content::Image {
                    media_type: "image/png".into(),
                    data: Vec::new().into(),
                },
                ash_core::Content::Text("after".into()),
                ash_core::Content::Image {
                    media_type: "image/jpeg".into(),
                    data: Vec::new().into(),
                },
            ],
        )))
        .unwrap();
        let item = detail(ash_app::ItemDetailBody::Tool {
            call_id: ash_core::ToolCallId::new(),
            name: "tool".into(),
            input: None,
            result: Some(result.clone()),
        });
        let json = serde_json::to_value(super::ItemDetail::from(&item)).unwrap();
        assert_eq!(json["body"]["result"], result);
        assert_eq!(
            json["body"]["result"],
            serde_json::json!({"Ok": {
                "text":"tool", "attachments":[
                    {"Text":"before"}, {"Image":{"media_type":"image/png","data":[]}},
                    {"Text":"after"}, {"Image":{"media_type":"image/jpeg","data":[]}}
                ]
            }})
        );
        assert!(json.get("provider").is_none());
    }

    #[test]
    fn channel_origin_exposes_its_trusted_source() {
        let source = super::MessageSource::from(&ash_core::MessageSource::Channel {
            channel_id: "feishu-main".into(),
            sender: "ou_sender".into(),
        });
        assert_eq!(
            serde_json::to_value(source).unwrap(),
            serde_json::json!({
                "kind":"channel", "channel_id":"feishu-main", "sender":"ou_sender"
            })
        );
    }

    #[test]
    fn preserved_history_is_exposed_without_execution_semantics() {
        // Preserved receipt prefixes are real cursor boundaries, not fabricated executions.
        let cursor = ash_core::TurnCursor::ThroughItem {
            turn_id: "00000000-0000-0000-0000-000000000002".parse().unwrap(),
            item_id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        };
        assert_eq!(
            serde_json::to_value(super::TurnCursor::from(cursor)).unwrap(),
            serde_json::json!({
                "kind": "through_item",
                "turn_id": "00000000-0000-0000-0000-000000000002",
                "item_id": "00000000-0000-0000-0000-000000000001"
            })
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
        let item = detail(ash_app::ItemDetailBody::Context { update });
        let json = serde_json::to_value(super::ItemDetail::from(&item)).unwrap();
        assert_eq!(json["body"]["kind"], "context");
        assert_eq!(json["body"]["update"]["kind"], "instructions");
        assert!(json.get("provider").is_none());
        assert!(json.get("system").is_none());
    }

    #[test]
    fn internal_response_markers_do_not_hide_the_final_answer_or_count_as_process() {
        let item = detail(ash_app::ItemDetailBody::Message {
            source: ash_core::MessageSource::Assistant,
            content: vec![ash_app::MessageContentView::Text {
                text: "final answer".into(),
                truncated: false,
            }],
            submission: None,
            reply_to: None,
        });
        let json = serde_json::to_value(super::ItemDetail::from(&item)).unwrap();
        assert_eq!(
            json["body"],
            serde_json::json!({
                "kind":"message", "source":{"kind":"assistant"},
                "content":[{"kind":"text","text":"final answer","truncated":false}],
                "submission":null, "reply_to":null
            })
        );
        assert!(json.get("provider").is_none());
    }

    #[test]
    fn message_snapshots_have_no_execution_file_changes() {
        for source in [
            ash_core::MessageSource::User,
            ash_core::MessageSource::Assistant,
        ] {
            let item = detail(ash_app::ItemDetailBody::Message {
                source,
                content: vec![ash_app::MessageContentView::Text {
                    text: "question".into(),
                    truncated: false,
                }],
                submission: None,
                reply_to: None,
            });
            let json = serde_json::to_value(super::ItemDetail::from(&item)).unwrap();
            assert!(json.get("changes").is_none());
            assert!(json["body"].get("changes").is_none());
        }
    }

    #[test]
    fn message_detail_preserves_bounded_text_and_image_indices() {
        let item = detail(ash_app::ItemDetailBody::Message {
            source: ash_core::MessageSource::User,
            content: vec![
                ash_app::MessageContentView::Text {
                    text: "prefix".into(),
                    truncated: true,
                },
                ash_app::MessageContentView::Image {
                    content_index: 1,
                    media_type: "image/png".into(),
                    alt: Some("图".into()),
                },
                ash_app::MessageContentView::Text {
                    text: "tail".into(),
                    truncated: false,
                },
                ash_app::MessageContentView::Image {
                    content_index: 3,
                    media_type: "image/jpeg".into(),
                    alt: None,
                },
            ],
            submission: None,
            reply_to: None,
        });
        let json = serde_json::to_value(super::ItemDetail::from(&item)).unwrap();
        assert_eq!(
            json["body"]["content"],
            serde_json::json!([
                {"kind":"text","text":"prefix","truncated":true},
                {"kind":"image","content_index":1,"media_type":"image/png","alt":"图"},
                {"kind":"text","text":"tail","truncated":false},
                {"kind":"image","content_index":3,"media_type":"image/jpeg","alt":null}
            ])
        );
        assert!(!json.to_string().contains("data"));
        assert!(json.get("provider").is_none());
    }
}
