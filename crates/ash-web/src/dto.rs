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
impl From<core::TurnStats> for Usage {
    fn from(v: core::TurnStats) -> Self {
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
    fn from(v: &core::TurnResult) -> Self {
        match v {
            core::TurnResult::Yielded => Self::Yielded,
            core::TurnResult::Stopped(reason) => Self::Stopped {
                reason: match reason {
                    core::StopReason::EndTurn => "end_turn".into(),
                    core::StopReason::MaxTokens => "max_tokens".into(),
                    core::StopReason::Other(s) => s.clone(),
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
pub struct Turn {
    pub id: String,
    pub session_id: String,
    pub kind: TurnKind,
    pub started_at: String,
    pub result: Option<TurnResult>,
    pub confirmed_usage: Usage,
}
#[derive(Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TurnKind {
    Input,
    Compaction,
}
impl From<&core::Turn> for Turn {
    fn from(v: &core::Turn) -> Self {
        Self {
            id: v.id.to_string(),
            session_id: v.session_id.to_string(),
            kind: match v.kind {
                core::TurnKind::Input => TurnKind::Input,
                core::TurnKind::Compaction => TurnKind::Compaction,
            },
            started_at: v.started_at.clone(),
            result: v.result.as_ref().map(Into::into),
            confirmed_usage: v.confirmed_usage.into(),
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
pub enum ForkPoint {
    Before { entry_id: String },
    Through { entry_id: String },
}
impl TryFrom<ForkPoint> for ash_app::ForkPoint {
    type Error = core::AshError;
    fn try_from(value: ForkPoint) -> Result<Self, Self::Error> {
        let parse = |id: String| {
            id.parse()
                .map_err(|e| core::AshError::Config(format!("invalid entry id: {e}")))
        };
        Ok(match value {
            ForkPoint::Before { entry_id } => Self::Before {
                entry_id: parse(entry_id)?,
            },
            ForkPoint::Through { entry_id } => Self::Through {
                entry_id: parse(entry_id)?,
            },
        })
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Origin {
    pub session_id: String,
    pub point: Option<ForkPoint>,
}
impl From<&ash_app::Origin> for Origin {
    fn from(v: &ash_app::Origin) -> Self {
        Self {
            session_id: v.session_id.to_string(),
            point: v.point.map(|p| match p {
                ash_app::ForkPoint::Before { entry_id } => ForkPoint::Before {
                    entry_id: entry_id.to_string(),
                },
                ash_app::ForkPoint::Through { entry_id } => ForkPoint::Through {
                    entry_id: entry_id.to_string(),
                },
            }),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub parent_id: Option<String>,
    pub root_id: String,
    pub name: String,
    pub title: Option<String>,
    pub model: String,
    pub profile: Option<String>,
    pub archived: bool,
    pub revision: String,
    pub origin: Option<Origin>,
    pub created_at: String,
    pub active_turn: Option<Turn>,
    pub last_turn: Option<Turn>,
    pub queued: usize,
    pub dispatch_enabled: bool,
    pub stopping: bool,
    pub usage: Usage,
}
impl From<&ash_app::SessionView> for Session {
    fn from(v: &ash_app::SessionView) -> Self {
        let s = &v.session;
        Self {
            id: s.id.to_string(),
            project_id: s.project_id.to_string(),
            parent_id: s.parent_id.map(|v| v.to_string()),
            root_id: s.root_id.to_string(),
            name: s.name.clone(),
            title: s.title.clone(),
            model: s.config.model.to_string(),
            profile: s.config.profile.as_ref().map(|v| v.name().to_string()),
            archived: s.archived,
            revision: s.revision.to_string(),
            origin: s.origin.as_ref().map(Into::into),
            created_at: s.created_at.clone(),
            active_turn: v.active_turn.as_ref().map(Into::into),
            last_turn: v.last_turn.as_ref().map(Into::into),
            queued: v.queued,
            dispatch_enabled: v.dispatch_enabled,
            stopping: v.stopping,
            usage: v.usage.into(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    User,
    Agent {
        turn_id: String,
        entry_id: String,
        tool_call_id: String,
    },
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Processing {
    Pending,
    Turn {
        turn_id: String,
        history_seq: String,
    },
    ConsumedBy {
        entry_id: String,
        tool_call_id: String,
    },
}
#[derive(Clone, Serialize, TS)]
pub struct ReceivedInput {
    pub entry_id: String,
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
#[derive(Clone, Serialize, TS)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[ts(type = "Record<string, Json>")]
    pub arguments: serde_json::Value,
    pub result: ToolResult,
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    Text { text: String },
    Thought { text: String, elapsed_seconds: f64 },
    ToolCall { call: ToolCall },
}
fn items(values: &[core::Item]) -> Vec<Item> {
    values
        .iter()
        .filter_map(|v| {
            Some(match v {
                core::Item::Text(text) => Item::Text { text: text.clone() },
                core::Item::Thought {
                    text,
                    elapsed_seconds,
                } => Item::Thought {
                    text: text.clone(),
                    elapsed_seconds: *elapsed_seconds as f64,
                },
                core::Item::Continuation(_) => return None,
                core::Item::ToolCall(call) => Item::ToolCall {
                    call: ToolCall {
                        id: call.id.to_string(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                        result: match &call.result {
                            Ok(out) => ToolResult::Ok {
                                text: out.text.clone(),
                                attachments: Input::from(&core::Input {
                                    content: out.attachments.clone(),
                                })
                                .content,
                                messages: out
                                    .messages
                                    .iter()
                                    .map(|m| ReceivedInput {
                                        entry_id: m.entry_id.to_string(),
                                        session_id: m.session_id.to_string(),
                                        input: (&m.input).into(),
                                    })
                                    .collect(),
                            },
                            Err(error) => ToolResult::Error {
                                error: error.clone(),
                            },
                        },
                    },
                },
            })
        })
        .collect()
}
#[derive(Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    Input {
        source: Source,
        in_reply_to: Option<String>,
        input: Input,
        queue_order: String,
        processing: Processing,
    },
    Output {
        turn_id: String,
        history_seq: String,
        items: Vec<Item>,
    },
    Summary {
        turn_id: String,
        history_seq: String,
        covered_through: String,
        text: String,
    },
}
impl From<&core::EntryBody> for Body {
    fn from(v: &core::EntryBody) -> Self {
        match v {
            core::EntryBody::Input {
                source,
                in_reply_to,
                input,
                queue_order,
                processing,
            } => Self::Input {
                source: match source {
                    core::InputSource::User => Source::User,
                    core::InputSource::Agent {
                        turn_id,
                        entry_id,
                        tool_call_id,
                    } => Source::Agent {
                        turn_id: turn_id.to_string(),
                        entry_id: entry_id.to_string(),
                        tool_call_id: tool_call_id.to_string(),
                    },
                },
                in_reply_to: in_reply_to.map(|v| v.to_string()),
                input: input.into(),
                queue_order: queue_order.0.to_string(),
                processing: match processing {
                    core::InputProcessing::Pending => Processing::Pending,
                    core::InputProcessing::Turn {
                        turn_id,
                        history_seq,
                    } => Processing::Turn {
                        turn_id: turn_id.to_string(),
                        history_seq: history_seq.0.to_string(),
                    },
                    core::InputProcessing::ConsumedBy {
                        entry_id,
                        tool_call_id,
                    } => Processing::ConsumedBy {
                        entry_id: entry_id.to_string(),
                        tool_call_id: tool_call_id.to_string(),
                    },
                },
            },
            core::EntryBody::Output {
                turn_id,
                history_seq,
                items: values,
            } => Self::Output {
                turn_id: turn_id.to_string(),
                history_seq: history_seq.0.to_string(),
                items: items(values),
            },
            core::EntryBody::Summary {
                turn_id,
                history_seq,
                covered_through,
                text,
            } => Self::Summary {
                turn_id: turn_id.to_string(),
                history_seq: history_seq.0.to_string(),
                covered_through: covered_through.0.to_string(),
                text: text.clone(),
            },
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Entry {
    pub id: String,
    pub session_id: String,
    pub created_at: String,
    pub discarded_at: Option<String>,
    pub body: Body,
}
impl From<&ash_app::EntryView> for Entry {
    fn from(v: &ash_app::EntryView) -> Self {
        let e = &v.entry;
        Self {
            id: e.id.to_string(),
            session_id: e.session_id.to_string(),
            created_at: e.created_at.clone(),
            discarded_at: e.discarded_at.clone(),
            body: (&e.body).into(),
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
pub struct Preview {
    pub session_id: String,
    pub turn_id: String,
    pub entry_id: String,
    pub text: String,
    pub thought: String,
    pub truncated: bool,
    #[ts(type = "Json | null")]
    pub tool: Option<serde_json::Value>,
}
impl From<&ash_app::Preview> for Preview {
    fn from(v: &ash_app::Preview) -> Self {
        Self {
            session_id: v.session_id.to_string(),
            turn_id: v.turn_id.to_string(),
            entry_id: v.entry_id.to_string(),
            text: v.text.clone(),
            thought: v.thought.clone(),
            truncated: v.truncated,
            tool: v.tool.clone(),
        }
    }
}
#[derive(Clone, Serialize, TS)]
pub struct Snapshot {
    pub scope: Scope,
    pub projects: Vec<Project>,
    pub sessions: Vec<Session>,
    pub entries: Vec<Entry>,
    pub turns: Vec<Turn>,
    pub previews: Vec<Preview>,
}
impl From<&ash_app::Snapshot> for Snapshot {
    fn from(v: &ash_app::Snapshot) -> Self {
        Self {
            scope: match &v.scope {
                ash_app::Scope::Projects => Scope::Projects,
                ash_app::Scope::Project { project_id } => Scope::Project {
                    project_id: project_id.to_string(),
                },
                ash_app::Scope::Session { session_id } => Scope::Session {
                    session_id: session_id.to_string(),
                },
            },
            projects: v.projects.iter().map(Into::into).collect(),
            sessions: v.sessions.iter().map(Into::into).collect(),
            entries: v.entries.iter().map(Into::into).collect(),
            turns: v.turns.iter().map(Into::into).collect(),
            previews: v.previews.iter().map(Into::into).collect(),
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
    Entry { entry: Entry },
    Turn { turn: Turn },
    Preview { preview: Preview },
}
impl From<&ash_app::Change> for Change {
    fn from(v: &ash_app::Change) -> Self {
        match v {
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
            ash_app::Change::Entry { view } => Self::Entry { entry: view.into() },
            ash_app::Change::Turn { turn } => Self::Turn { turn: turn.into() },
            ash_app::Change::Preview { preview } => Self::Preview {
                preview: preview.into(),
            },
        }
    }
}
pub(crate) fn typescript() -> String {
    let mut result = String::from("// Generated by cargo run -p ash-web --example export_protocol. Do not edit.\nexport type Json = null | boolean | number | string | Json[] | { [key: string]: Json };\n");
    let config = ts_rs::Config::default();
    for declaration in [
        Content::decl(&config),
        Input::decl(&config),
        Usage::decl(&config),
        TurnResult::decl(&config),
        TurnKind::decl(&config),
        Turn::decl(&config),
        ModelOption::decl(&config),
        Models::decl(&config),
        Project::decl(&config),
        ForkPoint::decl(&config),
        Origin::decl(&config),
        Session::decl(&config),
        Source::decl(&config),
        Processing::decl(&config),
        ReceivedInput::decl(&config),
        ToolResult::decl(&config),
        ToolCall::decl(&config),
        Item::decl(&config),
        Body::decl(&config),
        Entry::decl(&config),
        Scope::decl(&config),
        Preview::decl(&config),
        Snapshot::decl(&config),
        Change::decl(&config),
    ] {
        result.push_str("export ");
        result.push_str(&declaration);
        result.push('\n');
    }
    result
}
