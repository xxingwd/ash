#[cfg(target_os = "linux")]
mod agent_terminal;
#[cfg(target_os = "linux")]
pub use agent_terminal::CommandPreview;
mod app;
mod bots;
mod worktree;
pub use worktree::{GitBranch, UnusedWorktree};

mod background;
mod config;
#[cfg(all(test, unix))]
mod configured_extensions_tests;
mod domain;
mod execution;
mod extensions;
mod host_tools;

mod harness;
mod models;

mod persistence;
pub mod plugin;
mod preview;
mod project;
mod runtime;
mod schedules;
pub mod session_publication;
mod settings;
mod skills;
mod storage;
mod terminal;
#[cfg(target_os = "linux")]
mod terminal_process;

pub use storage::catalog::ArchivePage;
pub use storage::database::SCHEMA_VERSION;
pub use storage::session;

pub use app::{
    AgentMessage, App, BotView, ChildReceipt, ChildRequest, ChildSource, SessionOptions,
};
pub use bots::*;
pub use config::AppConfig;
pub use domain::*;

pub use ash_agent::ToolMode;
pub use harness::Harness;
pub use models::{
    Config as ModelConfiguration, Model as ModelDefinition, ModelDefaults, ModelList, ModelOption,
    Models, Provider as ProviderDefinition,
};

pub use preview::{StepPhase, StepPreview, StepPreviewBody};
pub use project::canonical_working_dir;
pub use schedules::{
    BotSchedule, ScheduleAction, ScheduleConfig, ScheduleNotificationResult, ScheduleRun,
    ScheduleRunPage, ScheduleRunResult, ScheduleRunStatus, ScheduleRunSummary, ScheduleTrigger,
};
pub use settings::{ExtensionConfiguration, McpExtension};
pub use skills::SkillInstallation;
pub use terminal::{Terminal, TerminalAttachment, TerminalSize};
