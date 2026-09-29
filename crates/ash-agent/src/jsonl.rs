use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use ash_core::{
    ash_data_dir, Conversation, Input, SessionId, SessionIdentity, SessionStats, SessionSummary,
    Step, StorageError, Turn, TurnId, TurnResult, TurnStats,
};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tracing::warn;

const MAX_SESSION_TITLE_CHARS: usize = 160;
const MAX_INIT_RECORD_BYTES: usize = 1024 * 1024;
const UNTITLED_CHAT: &str = "Untitled chat";

#[derive(Debug)]
pub(crate) struct StoredSession {
    pub(crate) name: Option<String>,
    pub(crate) definition: Option<crate::AgentConfig>,
    pub(crate) identity: SessionIdentity,
    pub(crate) conversation: Conversation,
}

#[derive(Debug)]
pub(crate) struct OpenedSession {
    pub(crate) session: StoredSession,
    pub(crate) writer: SessionWriter,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Config {
        config: crate::AgentConfig,
    },
    Title {
        title: String,
    },
    Init {
        definition: Option<crate::AgentConfig>,
        identity: SessionIdentity,
        created_at: String,
        title: String,
    },
    TurnStart {
        id: TurnId,
        input: Input,
    },
    TurnStep {
        step: Arc<Step>,
        #[serde(default, rename = "definition", skip_serializing)]
        _definition: Option<serde::de::IgnoredAny>,
    },
    TurnEnd {
        result: TurnResult,
        stats: TurnStats,
        summary: Option<String>,
    },
    Usage {
        stats: TurnStats,
    },
    Checkpoint {
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archived_stats: Option<SessionStats>,
    },
    Definition {
        #[serde(default, rename = "definition", skip_serializing)]
        _definition: Option<serde::de::IgnoredAny>,
    },
}

pub(crate) struct TurnStart {
    pub(crate) id: TurnId,
    pub(crate) input: Input,
}

#[derive(Debug)]
pub(crate) struct SessionWriter {
    initial_title: Option<String>,
    initial_definition: Option<crate::AgentConfig>,
    path: PathBuf,
    identity: SessionIdentity,
    file: Option<tokio::fs::File>,
    failed: bool,
}

impl SessionWriter {
    fn new(directory: &Path, identity: SessionIdentity) -> Self {
        Self {
            initial_title: None,
            initial_definition: None,
            path: directory.join(session_filename(identity.id())),
            identity,
            file: None,
            failed: false,
        }
    }

    fn existing(path: PathBuf, identity: SessionIdentity, file: tokio::fs::File) -> Self {
        Self {
            initial_title: None,
            initial_definition: None,
            path,
            identity,
            file: Some(file),
            failed: false,
        }
    }

    pub(crate) async fn initialize(&mut self, title: &Input) -> Result<(), ash_core::AshError> {
        self.append_with_title(Vec::new(), Some(title)).await
    }

    pub(crate) fn set_initial_title(&mut self, title: Option<String>) {
        self.initial_title = title;
    }

    #[cfg(test)]
    async fn commit_turn(
        &mut self,
        turn: Arc<Turn>,
        summary: Option<String>,
    ) -> Result<(), ash_core::AshError> {
        self.append(turn_records(turn.as_ref(), summary)).await
    }

    pub(crate) async fn commit_step(
        &mut self,
        start: Option<TurnStart>,
        step: Arc<Step>,
    ) -> Result<(), ash_core::AshError> {
        let mut records = start.into_iter().map(Record::from).collect::<Vec<_>>();
        records.push(Record::TurnStep {
            step,
            _definition: None,
        });
        self.append(records).await
    }

    pub(crate) async fn finish_turn(
        &mut self,
        start: Option<TurnStart>,
        result: TurnResult,
        stats: TurnStats,
        summary: Option<String>,
    ) -> Result<(), ash_core::AshError> {
        let mut records = start.into_iter().map(Record::from).collect::<Vec<_>>();
        records.push(Record::TurnEnd {
            result,
            stats,
            summary,
        });
        self.append(records).await
    }

    pub(crate) async fn configure(
        &mut self,
        config: crate::AgentConfig,
    ) -> Result<(), ash_core::AshError> {
        if self.file.is_none() {
            self.initial_definition = Some(config);
            Ok(())
        } else {
            self.append(vec![Record::Config { config }]).await
        }
    }

    pub(crate) fn set_definition(&mut self, definition: crate::AgentConfig) {
        if self.initial_definition.is_none() {
            self.initial_definition = Some(definition);
        }
    }

    #[cfg(test)]
    pub(crate) async fn checkpoint(&mut self, summary: String) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::Checkpoint {
            summary,
            archived_stats: None,
        }])
        .await
    }

    pub(crate) async fn checkpoint_with_usage(
        &mut self,
        summary: String,
        usage: TurnStats,
    ) -> Result<(), ash_core::AshError> {
        // The existing log contains the archived turns and usage; scanning rebuilds totals.
        self.append(vec![
            Record::Usage { stats: usage },
            Record::Checkpoint {
                summary,
                archived_stats: None,
            },
        ])
        .await
    }

    pub(crate) async fn record_usage(
        &mut self,
        stats: TurnStats,
    ) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::Usage { stats }]).await
    }

    pub(crate) async fn seed(
        &mut self,
        conversation: &Conversation,
        title: &Input,
    ) -> Result<(), ash_core::AshError> {
        // A seed has no archived turns to scan, so carry their totals explicitly.
        let mut records = conversation
            .summary()
            .map(|summary| Record::Checkpoint {
                summary: summary.to_string(),
                archived_stats: Some(conversation.archived_stats()),
            })
            .into_iter()
            .collect::<Vec<_>>();
        let mut usage_events = conversation.usage_events().iter().peekable();
        for position in 0..=conversation.turns().len() {
            while let Some(&(at, stats)) = usage_events.peek().copied() {
                if at != position {
                    break;
                }
                records.push(Record::Usage { stats });
                usage_events.next();
            }
            if let Some(turn) = conversation.turns().get(position) {
                records.extend(turn_records(turn, None));
            }
        }
        self.append_with_title(records, Some(title)).await
    }

    async fn append(&mut self, records: Vec<Record>) -> Result<(), ash_core::AshError> {
        self.append_with_title(records, None).await
    }

    async fn append_with_title(
        &mut self,
        records: Vec<Record>,
        title: Option<&Input>,
    ) -> Result<(), ash_core::AshError> {
        if records.is_empty() && title.is_none() {
            return Ok(());
        }
        if self.failed {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "session writer is unusable after a failed append",
            ))
            .into());
        }
        let result = self.append_inner(records, title).await;
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    async fn append_inner(
        &mut self,
        records: Vec<Record>,
        title: Option<&Input>,
    ) -> Result<(), ash_core::AshError> {
        let is_new = self.file.is_none();
        let directory = if is_new {
            Some(
                self.path
                    .parent()
                    .ok_or_else(|| {
                        StorageError::Io(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "session path has no parent directory",
                        ))
                    })?
                    .to_path_buf(),
            )
        } else {
            None
        };
        let mut data = Vec::new();
        if is_new {
            let first_input = records
                .iter()
                .find_map(|record| match record {
                    Record::TurnStart { input, .. } => Some(input),
                    Record::Config { .. }
                    | Record::Init { .. }
                    | Record::Title { .. }
                    | Record::TurnStep { .. }
                    | Record::TurnEnd { .. }
                    | Record::Usage { .. }
                    | Record::Definition { .. }
                    | Record::Checkpoint { .. } => None,
                })
                .or(title);
            let Some(first_input) = first_input else {
                return Err(corrupt("a new session must start with a turn"));
            };
            encode(
                &mut data,
                &Record::Init {
                    definition: self.initial_definition.clone(),
                    identity: self.identity,
                    created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                    title: self
                        .initial_title
                        .clone()
                        .unwrap_or_else(|| input_title(first_input)),
                },
            )?;
            if data.len() > MAX_INIT_RECORD_BYTES {
                return Err(corrupt(
                    "initial session definition exceeds the 1 MiB metadata limit",
                ));
            }
        }
        for record in records {
            encode(&mut data, &record)?;
        }

        if let Some(directory) = &directory {
            ensure_directory(directory).await?;
            self.file = Some(create_locked(&self.path).await?);
        }
        let file = self.file.as_mut().ok_or_else(|| {
            StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "session file is not open",
            ))
        })?;
        file.write_all(&data).await.map_err(StorageError::from)?;
        file.flush().await.map_err(StorageError::from)?;
        file.sync_data().await.map_err(StorageError::from)?;
        if let Some(directory) = &directory {
            sync_directory(directory).await?;
        }
        Ok(())
    }
}

impl From<TurnStart> for Record {
    fn from(start: TurnStart) -> Self {
        Self::TurnStart {
            id: start.id,
            input: start.input,
        }
    }
}

fn turn_records(turn: &Turn, summary: Option<String>) -> Vec<Record> {
    std::iter::once(Record::TurnStart {
        id: turn.id,
        input: turn.input.clone(),
    })
    .chain(turn.steps.iter().cloned().map(|step| Record::TurnStep {
        step,
        _definition: None,
    }))
    .chain(std::iter::once(Record::TurnEnd {
        result: turn.result.clone(),
        stats: turn.stats,
        summary,
    }))
    .collect()
}

pub(crate) struct JsonlSessionStore {
    directory: PathBuf,
}

impl Default for JsonlSessionStore {
    fn default() -> Self {
        Self::new(ash_data_dir().join("sessions"))
    }
}

impl JsonlSessionStore {
    pub(crate) fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) async fn open_new(
        &self,
        identity: SessionIdentity,
    ) -> Result<SessionWriter, ash_core::AshError> {
        ensure_directory(&self.directory).await?;
        Ok(SessionWriter::new(&self.directory, identity))
    }

    pub(crate) async fn receipt_recorded(
        &self,
        session: SessionId,
        message_id: &str,
    ) -> Result<bool, ash_core::AshError> {
        let mut file =
            match tokio::fs::File::open(self.directory.join(session_filename(session))).await {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(StorageError::from(error).into()),
            };
        let mut reader = BufReader::new(&mut file);
        let mut line = Vec::new();
        let mut matched = false;
        while read_complete_line(&mut reader, &mut line).await?.is_some() {
            let record = match serde_json::from_slice::<Record>(&line) {
                Ok(record) => record,
                Err(_) => return Ok(false),
            };
            match record {
                Record::TurnStart { .. } => matched = false,
                Record::TurnStep { step, .. } => {
                    matched |= step.tool_calls().any(|call| {
                        call.result.as_ref().ok().is_some_and(|output| {
                            output.receipt.as_ref().map_or_else(
                                || legacy_receipt_matches(call, message_id),
                                |receipt| receipt.id == message_id,
                            )
                        })
                    });
                }
                Record::TurnEnd { .. } if matched => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }

    pub(crate) async fn open(
        &self,
        session_id: SessionId,
    ) -> Result<Option<OpenedSession>, ash_core::AshError> {
        let path = self.directory.join(session_filename(session_id));
        if !tokio::fs::try_exists(&path)
            .await
            .map_err(StorageError::from)?
        {
            return Ok(None);
        }
        let mut file = open_locked(&path).await?;
        let replay = replay_file(&mut file, &path).await?;
        if replay.session.identity.id() != session_id {
            return Err(StorageError::IdentityMismatch {
                expected: session_id,
                actual: replay.session.identity.id(),
            }
            .into());
        }
        let length = file.metadata().await.map_err(StorageError::from)?.len();
        if replay.valid_len < length {
            file.set_len(replay.valid_len)
                .await
                .map_err(StorageError::from)?;
            file.sync_data().await.map_err(StorageError::from)?;
        }
        file.seek(std::io::SeekFrom::End(0))
            .await
            .map_err(StorageError::from)?;
        let writer = SessionWriter::existing(path, replay.session.identity, file);
        Ok(Some(OpenedSession {
            writer,
            session: replay.session,
        }))
    }

    #[cfg(test)]
    pub(crate) async fn load(
        &self,
        session_id: SessionId,
    ) -> Result<Option<StoredSession>, ash_core::AshError> {
        let path = self.directory.join(session_filename(session_id));
        if !tokio::fs::try_exists(&path)
            .await
            .map_err(StorageError::from)?
        {
            return Ok(None);
        }
        let mut file = tokio::fs::File::open(&path)
            .await
            .map_err(StorageError::from)?;
        let replay = replay_file(&mut file, &path).await?;
        Ok(Some(replay.session))
    }

    pub(crate) async fn list_roots(&self) -> Result<Vec<SessionSummary>, ash_core::AshError> {
        self.summaries(|identity| identity.is_root()).await
    }

    pub(crate) async fn tree(
        &self,
        root_id: SessionId,
    ) -> Result<Vec<SessionSummary>, ash_core::AshError> {
        self.summaries(|identity| identity.root_id() == root_id)
            .await
    }

    pub(crate) async fn delete_tree(
        &self,
        root_id: SessionId,
    ) -> Result<usize, ash_core::AshError> {
        let root_path = self.directory.join(session_filename(root_id));
        let mut paths = Vec::new();
        for path in self.session_paths().await? {
            let init = match read_init(&path).await {
                Ok(init) => init,
                Err(error) => {
                    warn!(path = %path.display(), %error, "skipping unreadable session");
                    continue;
                }
            };
            if init.identity.root_id() == root_id {
                paths.push(path);
            }
        }
        if tokio::fs::try_exists(&root_path)
            .await
            .map_err(StorageError::from)?
        {
            let root = read_init(&root_path).await?;
            if !root.identity.is_root() || root.identity.id() != root_id {
                return Err(StorageError::IdentityMismatch {
                    expected: root_id,
                    actual: root.identity.id(),
                }
                .into());
            }
        }

        let mut locks = Vec::with_capacity(paths.len());
        for path in &paths {
            locks.push(open_locked(path).await?);
        }
        for path in &paths {
            tokio::fs::remove_file(path)
                .await
                .map_err(StorageError::from)?;
        }
        drop(locks);
        if !paths.is_empty() {
            sync_directory(&self.directory).await?;
        }
        Ok(paths.len())
    }

    pub(crate) async fn delete_child(
        &self,
        identity: SessionIdentity,
    ) -> Result<(), ash_core::AshError> {
        if identity.is_root() {
            return Err(ash_core::AshError::Config(
                "cannot delete a root as a child session".into(),
            ));
        }
        let path = self.directory.join(session_filename(identity.id()));
        let lock = open_locked(&path).await?;
        if read_init(&path).await?.identity != identity {
            return Err(StorageError::Corrupt {
                message: format!("child identity does not match {}", path.display()),
                source: None,
            }
            .into());
        }
        tokio::fs::remove_file(&path)
            .await
            .map_err(StorageError::from)?;
        drop(lock);
        sync_directory(&self.directory).await?;
        Ok(())
    }

    async fn summaries(
        &self,
        includes: impl Fn(SessionIdentity) -> bool,
    ) -> Result<Vec<SessionSummary>, ash_core::AshError> {
        let mut summaries = Vec::new();
        for path in self.session_paths().await? {
            match open_metadata(&path).await {
                Ok((init, _reader)) if includes(init.identity) => summaries.push(SessionSummary {
                    session_id: init.identity.id(),
                    title: init.title,
                    created_at: display_created_at(&init.created_at),
                }),
                Ok(_) => {}
                Err(error) => warn!(path = %path.display(), %error, "skipping unreadable session"),
            }
        }
        Ok(summaries)
    }

    async fn session_paths(&self) -> Result<Vec<PathBuf>, ash_core::AshError> {
        let mut directory = match tokio::fs::read_dir(&self.directory).await {
            Ok(directory) => directory,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(StorageError::Io(error).into()),
        };
        let mut paths = Vec::new();
        while let Some(entry) = directory.next_entry().await.map_err(StorageError::from)? {
            let path = entry.path();
            if canonical_session_id(&path).is_some() {
                let modified = entry
                    .metadata()
                    .await
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                paths.push((modified, path));
            }
        }
        paths.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
        Ok(paths.into_iter().map(|(_, path)| path).collect())
    }
}

// Compatibility for records written before ToolOutput carried receipt metadata.
// New writes and live acknowledgement never inspect display text.
fn legacy_receipt_matches(call: &ash_core::ToolCall, message_id: &str) -> bool {
    call.name == "receive"
        && call
            .result
            .as_ref()
            .ok()
            .and_then(|output| serde_json::from_str::<serde_json::Value>(&output.text).ok())
            .is_some_and(|value| value["result"]["message_id"].as_str() == Some(message_id))
}

struct Init {
    definition: Option<crate::AgentConfig>,
    identity: SessionIdentity,
    created_at: String,
    title: String,
}

struct OpenTurn {
    id: TurnId,
    input: Input,
    steps: Vec<Arc<Step>>,
}

struct Replay {
    session: StoredSession,
    valid_len: u64,
}

struct SessionScan {
    init: Init,
    valid_len: u64,
    replay_offset: u64,
    archived_stats: SessionStats,
}

#[derive(Default)]
struct RecordValidator {
    ids: HashSet<TurnId>,
    open: Option<u64>,
}

impl RecordValidator {
    fn validate(
        &mut self,
        record: &Record,
        offset: u64,
        path: &Path,
    ) -> Result<Option<u64>, ash_core::AshError> {
        match record {
            Record::Title { title } => {
                if title.trim().is_empty() {
                    return Err(corrupt_at(path, "title cannot be empty", None));
                }
                Ok(None)
            }
            Record::Config { .. } if self.open.is_some() => Err(corrupt_at(
                path,
                "configuration appears inside open turn",
                None,
            )),
            Record::Config { .. } | Record::Definition { .. } => Ok(None),
            Record::Init { .. } => Err(corrupt_at(
                path,
                "Init record appears after the first line",
                None,
            )),
            Record::TurnStart { id, .. } => {
                if self.open.is_some() {
                    return Err(corrupt_at(
                        path,
                        "turn starts before previous turn ends",
                        None,
                    ));
                }
                if !self.ids.insert(*id) {
                    return Err(corrupt_at(path, "duplicate turn id", None));
                }
                self.open = Some(offset);
                Ok(None)
            }
            Record::TurnStep { .. } => {
                if self.open.is_none() {
                    return Err(corrupt_at(path, "turn step appears outside a turn", None));
                }
                Ok(None)
            }
            Record::TurnEnd { summary, .. } => {
                let start = self
                    .open
                    .take()
                    .ok_or_else(|| corrupt_at(path, "turn ends without starting", None))?;
                validate_summary(summary.as_deref(), path)?;
                Ok(summary.is_some().then_some(start))
            }
            Record::Usage { .. } if self.open.is_some() => {
                Err(corrupt_at(path, "usage appears inside open turn", None))
            }
            Record::Usage { .. } => Ok(None),
            Record::Checkpoint { summary, .. } => {
                if self.open.is_some() {
                    return Err(corrupt_at(
                        path,
                        "checkpoint appears inside open turn",
                        None,
                    ));
                }
                validate_summary(Some(summary), path)?;
                Ok(Some(offset))
            }
        }
    }

    fn open_offset(&self) -> Option<u64> {
        self.open
    }
}

async fn replay_file(
    file: &mut tokio::fs::File,
    path: &Path,
) -> Result<Replay, ash_core::AshError> {
    let scan = scan_file(file, path).await?;
    file.seek(std::io::SeekFrom::Start(scan.replay_offset))
        .await
        .map_err(StorageError::from)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut conversation = Conversation::with_archived_stats(scan.archived_stats);
    let mut open = None;
    loop {
        let Some(_) = read_complete_line(&mut reader, &mut line).await? else {
            break;
        };
        if line.is_empty() {
            continue;
        }
        match decode(&line, path)? {
            Record::Config { .. } | Record::Definition { .. } | Record::Title { .. } => {}
            Record::Init { .. } => {
                return Err(corrupt_at(
                    path,
                    "Init record appears after the first line",
                    None,
                ));
            }
            Record::TurnStart { id, input } => {
                open = Some(OpenTurn {
                    id,
                    input,
                    steps: Vec::new(),
                });
            }
            Record::TurnStep { step, .. } => {
                let active = open
                    .as_mut()
                    .ok_or_else(|| corrupt_at(path, "turn step appears outside a turn", None))?;
                active.steps.push(step);
            }
            Record::TurnEnd {
                result,
                stats,
                summary,
            } => {
                let active = open
                    .take()
                    .ok_or_else(|| corrupt_at(path, "turn ends without starting", None))?;
                conversation.push(
                    Arc::new(Turn {
                        id: active.id,
                        input: active.input,
                        steps: active.steps,
                        result,
                        stats,
                    }),
                    summary,
                );
            }
            Record::Usage { stats } => conversation.record_usage(stats),
            Record::Checkpoint { summary, .. } => {
                conversation.compact(summary);
            }
        }
    }
    Ok(Replay {
        session: StoredSession {
            name: Some(scan.init.title),
            definition: scan.init.definition,
            identity: scan.init.identity,
            conversation,
        },
        valid_len: scan.valid_len,
    })
}

async fn scan_file(
    file: &mut tokio::fs::File,
    path: &Path,
) -> Result<SessionScan, ash_core::AshError> {
    file.seek(std::io::SeekFrom::Start(0))
        .await
        .map_err(StorageError::from)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut valid_len = 0_u64;
    let mut init = loop {
        let read = read_init_line(&mut reader, &mut line, path).await?;
        valid_len += read as u64;
        if !line.is_empty() {
            break init_from_record(decode(&line, path)?, path)?;
        }
    };
    let mut validator = RecordValidator::default();
    let mut replay_offset = valid_len;
    let mut totals = SessionStats::default();
    let mut archived_stats = totals;
    let mut tool_calls = 0u64;
    loop {
        let offset = valid_len;
        let Some(read) = read_complete_line(&mut reader, &mut line).await? else {
            break;
        };
        valid_len = valid_len.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if line.is_empty() {
            continue;
        }
        let record = decode(&line, path)?;
        if let Some(boundary) = validator.validate(&record, offset, path)? {
            replay_offset = boundary;
            archived_stats = totals;
        }
        match record {
            Record::Config { config } => init.definition = Some(config),
            Record::Title { .. } => {}
            Record::TurnStart { .. } => {
                tool_calls = 0;
            }
            Record::TurnStep { step, .. } => {
                tool_calls = tool_calls.saturating_add(step.tool_calls().count() as u64);
            }
            Record::TurnEnd { stats, .. } => {
                totals = totals.saturating_add(SessionStats {
                    turns: 1,
                    usage: stats,
                    completed_tool_calls: tool_calls,
                });
            }
            Record::Usage { stats } => {
                totals.usage = totals.usage.saturating_add(stats);
            }
            Record::Checkpoint {
                archived_stats: Some(stats),
                ..
            } => {
                totals = stats;
                archived_stats = stats;
            }
            _ => {}
        }
    }
    let valid_len = validator.open_offset().unwrap_or(valid_len);
    Ok(SessionScan {
        init,
        valid_len,
        replay_offset,
        archived_stats,
    })
}

async fn read_complete_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> Result<Option<usize>, ash_core::AshError> {
    line.clear();
    let read = reader
        .read_until(b'\n', line)
        .await
        .map_err(StorageError::from)?;
    if read == 0 || !line.ends_with(b"\n") {
        return Ok(None);
    }
    line.pop();
    Ok(Some(read))
}

async fn read_init(path: &Path) -> Result<Init, ash_core::AshError> {
    open_metadata(path).await.map(|(init, _)| init)
}

async fn open_metadata(
    path: &Path,
) -> Result<(Init, BufReader<tokio::fs::File>), ash_core::AshError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(StorageError::from)?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    read_init_line(&mut reader, &mut line, path).await?;
    let init = init_from_record(decode(&line, path)?, path)?;
    Ok((init, reader))
}

async fn read_init_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    path: &Path,
) -> Result<usize, ash_core::AshError> {
    line.clear();
    let bytes = reader
        .take(MAX_INIT_RECORD_BYTES as u64 + 1)
        .read_until(b'\n', line)
        .await
        .map_err(StorageError::from)?;
    if bytes > MAX_INIT_RECORD_BYTES {
        return Err(corrupt_at(path, "Init record is too large", None));
    }
    if bytes == 0 || !line.ends_with(b"\n") {
        return Err(corrupt_at(path, "missing complete Init record", None));
    }
    line.pop();
    Ok(bytes)
}

fn init_from_record(record: Record, path: &Path) -> Result<Init, ash_core::AshError> {
    match record {
        Record::Init {
            definition,
            identity,
            created_at,
            title,
        } if !created_at.trim().is_empty() && !title.trim().is_empty() => Ok(Init {
            definition,
            identity,
            created_at,
            title,
        }),
        Record::Init { .. } => Err(corrupt_at(path, "Init fields cannot be empty", None)),
        Record::Config { .. }
        | Record::Title { .. }
        | Record::TurnStart { .. }
        | Record::Definition { .. }
        | Record::TurnStep { .. }
        | Record::TurnEnd { .. }
        | Record::Usage { .. }
        | Record::Checkpoint { .. } => Err(corrupt_at(path, "first record is not Init", None)),
    }
}

fn validate_summary(summary: Option<&str>, path: &Path) -> Result<(), ash_core::AshError> {
    if summary.is_some_and(|summary| summary.trim().is_empty()) {
        return Err(corrupt_at(path, "checkpoint summary cannot be empty", None));
    }
    Ok(())
}

fn encode(data: &mut Vec<u8>, record: &Record) -> Result<(), ash_core::AshError> {
    serde_json::to_writer(&mut *data, record)
        .map_err(|error| corrupt_with_source("cannot encode session record", error))?;
    data.push(b'\n');
    Ok(())
}

fn decode(line: &[u8], path: &Path) -> Result<Record, ash_core::AshError> {
    serde_json::from_slice(line).map_err(|error| {
        corrupt_at(
            path,
            "invalid complete session record",
            Some(Box::new(error)),
        )
    })
}

fn corrupt(message: impl Into<String>) -> ash_core::AshError {
    StorageError::Corrupt {
        message: message.into(),
        source: None,
    }
    .into()
}

fn corrupt_with_source(
    message: impl Into<String>,
    source: impl std::error::Error + Send + Sync + 'static,
) -> ash_core::AshError {
    StorageError::Corrupt {
        message: message.into(),
        source: Some(Box::new(source)),
    }
    .into()
}

fn corrupt_at(
    path: &Path,
    message: &str,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
) -> ash_core::AshError {
    StorageError::Corrupt {
        message: format!("{}: {message}", path.display()),
        source,
    }
    .into()
}

async fn ensure_directory(path: &Path) -> Result<(), ash_core::AshError> {
    if tokio::fs::try_exists(path)
        .await
        .map_err(StorageError::from)?
    {
        return Ok(());
    }
    tokio::fs::create_dir_all(path)
        .await
        .map_err(StorageError::from)?;
    if let Some(parent) = path.parent() {
        sync_directory(parent).await?;
    }
    Ok(())
}

async fn sync_directory(path: &Path) -> Result<(), ash_core::AshError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || std::fs::File::open(path)?.sync_all())
        .await
        .map_err(|error| {
            StorageError::Io(std::io::Error::other(format!(
                "directory sync task failed: {error}"
            )))
        })?
        .map_err(StorageError::from)?;
    Ok(())
}

async fn create_locked(path: &Path) -> Result<tokio::fs::File, ash_core::AshError> {
    locked(path, true).await
}

async fn open_locked(path: &Path) -> Result<tokio::fs::File, ash_core::AshError> {
    locked(path, false).await
}

async fn locked(path: &Path, create_new: bool) -> Result<tokio::fs::File, ash_core::AshError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).append(true);
    if create_new {
        options.create_new(true);
    }
    let file = options.open(path).map_err(StorageError::from)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => StorageError::AlreadyOpen {
            path: path.display().to_string(),
        },
        std::fs::TryLockError::Error(error) => StorageError::Io(error),
    })?;
    Ok(tokio::fs::File::from_std(file))
}

fn session_filename(session_id: SessionId) -> String {
    format!("{session_id}.jsonl")
}

fn canonical_session_id(path: &Path) -> Option<SessionId> {
    if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
        return None;
    }
    path.file_stem()?.to_str()?.parse().ok()
}

pub(crate) fn input_title(input: &Input) -> String {
    shorten_title(input.title().unwrap_or(UNTITLED_CHAT))
}

fn shorten_title(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if title.is_empty() {
        UNTITLED_CHAT
    } else {
        &title
    };
    let mut chars = title.chars();
    let prefix = chars
        .by_ref()
        .take(MAX_SESSION_TITLE_CHARS)
        .collect::<String>();
    if chars.next().is_none() {
        return prefix;
    }
    prefix
        .chars()
        .take(MAX_SESSION_TITLE_CHARS - 3)
        .chain("...".chars())
        .collect()
}

fn display_created_at(created_at: &str) -> String {
    DateTime::parse_from_rfc3339(created_at).map_or_else(
        |_| created_at.to_string(),
        |created_at| {
            created_at
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{
        Content, Item, Step, StopReason, ToolCall, ToolCallId, ToolOutput, TurnResult, TurnStats,
    };
    use tempfile::TempDir;

    #[test]
    fn legacy_definitions_are_ignored_without_skipping_steps() {
        let path = Path::new("legacy.jsonl");
        let step = serde_json::json!({"type": "turn_step", "step": {"items": [{"Text": "kept"}]}, "definition": {"invalid_legacy_shape": true}});
        let record = decode(step.to_string().as_bytes(), path).unwrap();
        let Record::TurnStep { step, .. } = record else {
            panic!("expected step")
        };
        assert_eq!(step.items[0].text(), Some("kept"));
        assert!(decode(
            br#"{"type":"definition","definition":{"ignored":true}}"#,
            path
        )
        .is_ok());
        let encoded = serde_json::to_value(Record::TurnStep {
            step,
            _definition: None,
        })
        .unwrap();
        assert!(encoded.get("definition").is_none());
    }

    #[tokio::test]
    async fn restores_records_with_unknown_fields() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let expected = tool_turn(1);
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(0, "first"), None).await.unwrap();
        writer.checkpoint("earlier turns".into()).await.unwrap();
        writer.commit_turn(expected.clone(), None).await.unwrap();
        drop(writer);

        let path = directory.path().join(session_filename(id));
        let data = tokio::fs::read_to_string(&path).await.unwrap();
        let data = data
            .lines()
            .map(|line| {
                let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
                record["future_field"] = serde_json::json!({"nested": [1, true]});
                record.to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        tokio::fs::write(&path, data).await.unwrap();

        let opened = store.open(id).await.unwrap().unwrap();
        assert_eq!(opened.session.conversation.summary(), Some("earlier turns"));
        assert_eq!(opened.session.conversation.turns(), &[expected]);
        assert!(decode(br#"{"type":"future_record"}"#, &path).is_err());
        assert!(decode(br#"{"type":"turn_start","id":1}"#, &path).is_err());
    }

    #[tokio::test]
    async fn configuration_survives_checkpoint_and_interrupted_turn() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        let agent = crate::Agent::new(ash_core::ModelId::new("first"), Vec::new());
        writer.configure(agent.config()).await.unwrap();
        writer.commit_turn(turn(0, "first"), None).await.unwrap();
        let updated = agent
            .with_model(ash_core::ModelId::new("second"))
            .with_max_context_tokens(32000)
            .config();
        writer.configure(updated.clone()).await.unwrap();
        writer
            .checkpoint("earlier conversation".into())
            .await
            .unwrap();
        writer
            .commit_step(
                Some(TurnStart {
                    id: TurnId::new(),
                    input: "interrupted".into(),
                }),
                Arc::new(Step { items: Vec::new() }),
            )
            .await
            .unwrap();
        drop(writer);

        let opened = store.open(id).await.unwrap().unwrap();
        assert_eq!(opened.session.definition, Some(updated));
        assert_eq!(
            opened.session.conversation.summary(),
            Some("earlier conversation")
        );
        assert!(opened.session.conversation.turns().is_empty());
    }

    #[tokio::test]
    async fn receipts_require_a_complete_turn_and_support_legacy_records() {
        for legacy in [false, true] {
            let directory = TempDir::new().unwrap();
            let store = JsonlSessionStore::new(directory.path());
            let id = SessionId::new();
            let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
            let output = ToolOutput {
                // Typed receipts do not depend on the name or even JSON display text.
                text: if legacy {
                    r#"{"result":{"message_id":"receipt"}}"#.into()
                } else {
                    "plain display text".into()
                },
                receipt: (!legacy).then(|| ash_core::ToolReceipt {
                    id: "receipt".into(),
                }),
                ..ToolOutput::default()
            };
            let step = Arc::new(Step {
                items: vec![Item::ToolCall(ToolCall {
                    id: ToolCallId::new(),
                    name: if legacy { "receive" } else { "renamed_tool" }.into(),
                    arguments: serde_json::json!({}),
                    result: Ok(output),
                })],
            });
            writer
                .commit_step(
                    Some(TurnStart {
                        id: TurnId::new(),
                        input: "collect".into(),
                    }),
                    step,
                )
                .await
                .unwrap();
            assert!(!store.receipt_recorded(id, "receipt").await.unwrap());
            writer
                .finish_turn(
                    None,
                    TurnResult::Stopped(StopReason::EndTurn),
                    TurnStats::default(),
                    None,
                )
                .await
                .unwrap();
            assert!(store.receipt_recorded(id, "receipt").await.unwrap());
            assert!(!store.receipt_recorded(id, "other").await.unwrap());
            drop(writer);
            let path = directory.path().join(session_filename(id));
            let bytes = std::fs::read(&path).unwrap();
            std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
            assert!(!store.receipt_recorded(id, "receipt").await.unwrap());
        }
    }

    #[tokio::test]
    async fn input_titles_survive_compaction_and_interrupted_turn_recovery() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        // Metadata alone must not create an empty resumable conversation.
        assert!(store.list_roots().await.unwrap().is_empty());
        writer
            .commit_turn(turn(1, "fallback input"), None)
            .await
            .unwrap();
        writer.checkpoint("summary".into()).await.unwrap();
        writer
            .append(vec![Record::TurnStart {
                id: TurnId::from_u128(2),
                input: "unfinished".into(),
            }])
            .await
            .unwrap();
        writer
            .append(vec![Record::Title {
                title: "legacy generated title".into(),
            }])
            .await
            .unwrap();
        drop(writer);
        let path = directory.path().join(session_filename(id));
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .await
            .unwrap();
        file.write_all(b"{\"type\":\"title\",\"title\":\"partial\"}")
            .await
            .unwrap();
        drop(file);
        assert_eq!(store.list_roots().await.unwrap()[0].title, "fallback input");
        for _ in 0..2 {
            let opened = store.open(id).await.unwrap().unwrap();
            assert_eq!(opened.session.name.as_deref(), Some("fallback input"));
            assert_eq!(opened.session.conversation.summary(), Some("summary"));
            assert!(opened.session.conversation.turns().is_empty());
            drop(opened);
        }
        assert_eq!(store.list_roots().await.unwrap()[0].title, "fallback input");
        assert_eq!(store.delete_tree(id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn listing_uses_input_titles_and_filters_children() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let root = SessionIdentity::root(SessionId::new());
        let unnamed = SessionIdentity::root(SessionId::new());
        let child = root.child();
        for (identity, input) in [
            (root, "root input"),
            (unnamed, "fallback"),
            (child, "child"),
        ] {
            let mut writer = store.open_new(identity).await.unwrap();
            writer.commit_turn(turn(1, input), None).await.unwrap();
            if identity == root {
                writer
                    .append(vec![Record::Title {
                        title: "legacy generated title".into(),
                    }])
                    .await
                    .unwrap();
            }
        }

        let titles = |summaries: Vec<SessionSummary>| {
            summaries
                .into_iter()
                .map(|summary| (summary.session_id, summary.title))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        assert_eq!(
            titles(store.list_roots().await.unwrap()),
            [
                (root.id(), "root input".into()),
                (unnamed.id(), "fallback".into())
            ]
            .into()
        );
        assert_eq!(
            titles(store.tree(root.id()).await.unwrap()),
            [
                (root.id(), "root input".into()),
                (child.id(), "child".into())
            ]
            .into()
        );
    }

    #[tokio::test]
    async fn delete_child_checks_identity_before_removing_session() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let root = SessionIdentity::root(SessionId::new());
        let child = root.child();
        let mut writer = store.open_new(child).await.unwrap();
        writer.commit_turn(turn(1, "child"), None).await.unwrap();
        drop(writer);

        let path = directory.path().join(session_filename(child.id()));
        assert!(store.delete_child(root).await.is_err());
        let wrong_root = SessionId::new();
        let wrong_identity =
            SessionIdentity::try_from_parts(child.id(), wrong_root, Some(root.id())).unwrap();
        assert!(store.delete_child(wrong_identity).await.is_err());
        assert!(path.exists());

        store.delete_child(child).await.unwrap();
        assert!(!path.exists());
    }

    fn turn(id: u128, input: &str) -> Arc<Turn> {
        Arc::new(Turn {
            id: ash_core::TurnId::from_u128(id),
            input: input.into(),
            steps: Vec::new(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats::default(),
        })
    }

    fn tool_turn(id: u128) -> Arc<Turn> {
        Arc::new(Turn {
            id: ash_core::TurnId::from_u128(id),
            input: "inspect".into(),
            steps: vec![Arc::new(Step {
                items: vec![Item::ToolCall(ToolCall {
                    id: ToolCallId::from_provider("call"),
                    name: "read".to_string(),
                    arguments: serde_json::json!({}),
                    result: Ok("done".into()),
                })],
            })],
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats::default(),
        })
    }

    #[tokio::test]
    async fn root_commit_is_init_start_then_end() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();

        writer.commit_turn(turn(1, "hello"), None).await.unwrap();

        let data = tokio::fs::read_to_string(directory.path().join(session_filename(id)))
            .await
            .unwrap();
        let lines = data.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 3);
        let init = serde_json::from_str::<serde_json::Value>(lines[0]).unwrap();
        assert_eq!(init["type"], "init");
        assert_eq!(init["title"], "hello");
        assert!(init.get("turn").is_none());
        assert!(init.get("turns").is_none());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(lines[1]).unwrap()["type"],
            "turn_start"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(lines[2]).unwrap()["type"],
            "turn_end"
        );
    }

    #[tokio::test]
    async fn turn_summary_replays_at_the_turn_boundary() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        let second = turn(2, "second");
        writer
            .commit_turn(Arc::clone(&second), Some("first summary".to_string()))
            .await
            .unwrap();
        drop(writer);

        let stored = store.load(id).await.unwrap().unwrap();
        let context = stored.conversation.context();
        assert_eq!(context.summary(), Some("first summary"));
        assert_eq!(context.turns(), &[second]);
        assert_eq!(stored.conversation.turns().len(), 1);
    }

    #[tokio::test]
    async fn turn_round_trip_preserves_structured_content() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let expected = Arc::new(Turn {
            id: ash_core::TurnId::from_u128(1),
            input: ash_core::Input {
                content: vec![
                    Content::Text("inspect".to_string()),
                    Content::Image {
                        media_type: "image/png".to_string(),
                        data: vec![1, 2, 3],
                    },
                ],
            },
            steps: vec![Arc::new(Step {
                items: vec![
                    Item::Thought {
                        text: "reasoning".to_string(),
                        elapsed_seconds: 2,
                    },
                    Item::ToolCall(ToolCall {
                        id: ToolCallId::from_provider("call"),
                        name: "read".to_string(),
                        arguments: serde_json::json!({"path": "file.png"}),
                        result: Ok(ToolOutput::with_attachments(
                            "done",
                            vec![Content::Image {
                                media_type: "image/png".to_string(),
                                data: vec![4, 5, 6],
                            }],
                        )),
                    }),
                    Item::Text("answer".to_string()),
                ],
            })],
            result: TurnResult::Stopped(StopReason::EndTurn),
            stats: TurnStats {
                input_tokens: 10,
                output_tokens: 5,
                generation_ms: 20,
            },
        });
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer
            .commit_turn(Arc::clone(&expected), None)
            .await
            .unwrap();
        drop(writer);

        let stored = store.load(id).await.unwrap().unwrap();

        assert_eq!(stored.conversation.turns(), &[expected]);
    }

    #[tokio::test]
    async fn derived_tool_count_remains_canonical_with_legacy_stats() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let path = directory.path().join(session_filename(id));
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(tool_turn(1), None).await.unwrap();
        drop(writer);

        let data = tokio::fs::read_to_string(&path).await.unwrap();
        let mut records = data
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert!(records[2].get("stats").is_none());
        assert!(records[3]["stats"].get("tool_calls").is_none());
        records[3]["stats"]["tool_calls"] = serde_json::json!(99);
        let data = records
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        tokio::fs::write(&path, data).await.unwrap();

        let stored = store.load(id).await.unwrap().unwrap();

        let turn = &stored.conversation.turns()[0];
        assert_eq!(turn.completed_tool_calls(), 1, "steps are canonical");
    }

    #[tokio::test]
    async fn checkpoint_replays_after_all_existing_turns() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer.checkpoint("all turns".to_string()).await.unwrap();
        drop(writer);

        let stored = store.load(id).await.unwrap().unwrap();
        let context = stored.conversation.context();
        assert_eq!(context.summary(), Some("all turns"));
        assert!(context.turns().is_empty());
        assert!(stored.conversation.turns().is_empty());
    }

    #[tokio::test]
    async fn usage_records_survive_replay_and_fork_seed() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let first_usage = TurnStats {
            input_tokens: 12,
            ..TurnStats::default()
        };
        let later_usage = TurnStats {
            input_tokens: 25,
            ..TurnStats::default()
        };
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer.record_usage(first_usage).await.unwrap();
        writer.commit_turn(turn(2, "second"), None).await.unwrap();
        writer.record_usage(later_usage).await.unwrap();
        drop(writer);

        let loaded = store.load(id).await.unwrap().unwrap().conversation;
        assert_eq!(loaded.stats().usage.input_tokens, 37);
        let (fork, input) = loaded.before(TurnId::from_u128(2)).unwrap();
        assert_eq!(fork.stats().usage, first_usage);
        let fork_id = SessionId::new();
        let mut fork_writer = store
            .open_new(SessionIdentity::root(fork_id))
            .await
            .unwrap();
        fork_writer.seed(&fork, &input).await.unwrap();
        drop(fork_writer);
        let restored = store.load(fork_id).await.unwrap().unwrap().conversation;
        assert_eq!(restored.stats(), fork.stats());
        assert_eq!(restored.usage_events(), fork.usage_events());
    }

    #[tokio::test]
    async fn session_totals_survive_compaction_restore_fork_and_unfinished_tail() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        let mut expected = Conversation::new();
        for index in 1..=4 {
            let mut turn = tool_turn(index);
            Arc::make_mut(&mut turn).stats = TurnStats {
                input_tokens: 100 * index as u64,
                output_tokens: 10,
                generation_ms: 50,
            };
            let summary = (index == 3).then(|| "automatic summary".to_string());
            writer
                .commit_turn(turn.clone(), summary.clone())
                .await
                .unwrap();
            expected.push(turn, summary);
            if index == 2 {
                writer.checkpoint("manual summary".into()).await.unwrap();
                expected.compact("manual summary".into());
            }
        }
        // A persisted step without TurnEnd must not contribute to totals.
        writer
            .commit_step(
                Some(TurnStart {
                    id: TurnId::from_u128(5),
                    input: Input::user("unfinished"),
                }),
                tool_turn(5).steps[0].clone(),
            )
            .await
            .unwrap();
        drop(writer);
        let loaded = store.load(id).await.unwrap().unwrap().conversation;
        assert_eq!(loaded.stats(), expected.stats());
        assert_eq!(loaded.stats().turns, 4);
        assert_eq!(loaded.stats().usage.input_tokens, 1000);
        assert_eq!(loaded.stats().completed_tool_calls, 4);
        assert_eq!(loaded.turns().len(), 2);
        // Fork before the last visible turn retains archived totals plus its prefix.
        let (fork, input) = loaded.before(TurnId::from_u128(4)).unwrap();
        assert_eq!(fork.stats().turns, 3);
        assert_eq!(fork.stats().usage.input_tokens, 600);
        let fork_id = SessionId::new();
        let mut writer = store
            .open_new(SessionIdentity::root(fork_id))
            .await
            .unwrap();
        writer.seed(&fork, &input).await.unwrap();
        writer.checkpoint("fork compacted".into()).await.unwrap();
        drop(writer);
        let restored = store
            .open(fork_id)
            .await
            .unwrap()
            .unwrap()
            .session
            .conversation;
        assert!(restored.turns().is_empty());
        assert_eq!(restored.stats(), fork.stats());
        assert_eq!(
            store
                .open(fork_id)
                .await
                .unwrap()
                .unwrap()
                .session
                .conversation
                .stats(),
            fork.stats()
        );
    }

    #[tokio::test]
    async fn replay_keeps_only_the_latest_checkpoint_and_its_tail() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer
            .checkpoint("first summary".to_string())
            .await
            .unwrap();
        writer.commit_turn(turn(2, "second"), None).await.unwrap();
        writer
            .checkpoint("latest summary".to_string())
            .await
            .unwrap();
        let tail = turn(3, "tail");
        writer.commit_turn(Arc::clone(&tail), None).await.unwrap();
        drop(writer);

        let stored = store.load(id).await.unwrap().unwrap();

        assert_eq!(stored.conversation.summary(), Some("latest summary"));
        assert_eq!(stored.conversation.turns(), &[tail]);
    }

    #[tokio::test]
    async fn seed_writes_independent_turn_records_without_summaries() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        let mut conversation = Conversation::new();
        conversation.push(turn(1, "first"), None);
        conversation.push(turn(2, "second"), None);
        writer
            .seed(&conversation, &Input::user("first"))
            .await
            .unwrap();
        drop(writer);

        let data = tokio::fs::read_to_string(directory.path().join(session_filename(id)))
            .await
            .unwrap();
        let records = data
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 5);
        assert_eq!(records[0]["title"], "first");
        assert_eq!(records[1]["type"], "turn_start");
        assert_eq!(records[2]["summary"], serde_json::Value::Null);
        assert_eq!(records[3]["type"], "turn_start");
        assert_eq!(records[4]["summary"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn seed_preserves_a_checkpoint_before_loaded_turns() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        let mut conversation = Conversation::new();
        conversation.compact("older turns".to_string());
        let tail = turn(2, "tail");
        conversation.push(Arc::clone(&tail), None);

        writer
            .seed(&conversation, &Input::user("selected"))
            .await
            .unwrap();
        drop(writer);

        let stored = store.load(id).await.unwrap().unwrap();
        assert_eq!(stored.conversation.summary(), Some("older turns"));
        assert_eq!(stored.conversation.turns(), &[tail]);
    }

    #[tokio::test]
    async fn open_turn_is_discarded_and_truncated_on_open() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let step = Arc::new(tool_turn(1).steps[0].clone());
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(0, "complete"), None).await.unwrap();
        writer
            .commit_step(
                Some(TurnStart {
                    id: ash_core::TurnId::from_u128(1),
                    input: Input::user("inspect"),
                }),
                Arc::clone(&step),
            )
            .await
            .unwrap();
        drop(writer);

        let opened = store.open(id).await.unwrap().unwrap();
        assert_eq!(
            opened.session.conversation.turns()[0].input.text(),
            "complete"
        );
        drop(opened);

        let records = tokio::fs::read_to_string(directory.path().join(session_filename(id)))
            .await
            .unwrap();
        assert_eq!(records.lines().count(), 3);
    }

    #[tokio::test]
    async fn incomplete_tail_is_truncated_on_open() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "hello"), None).await.unwrap();
        drop(writer);
        let path = directory.path().join(session_filename(id));
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .await
            .unwrap();
        file.write_all(b"{\"type\":").await.unwrap();
        drop(file);

        let opened = store.open(id).await.unwrap().unwrap();
        drop(opened);

        assert!(tokio::fs::read(&path).await.unwrap().ends_with(b"\n"));
    }

    #[tokio::test]
    async fn complete_invalid_record_is_corrupt() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "hello"), None).await.unwrap();
        drop(writer);
        let path = directory.path().join(session_filename(id));
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .await
            .unwrap();
        file.write_all(b"not-json\n").await.unwrap();

        assert!(matches!(
            store.open(id).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
    }

    #[tokio::test]
    async fn duplicate_turn_id_is_corrupt() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer.commit_turn(turn(1, "again"), None).await.unwrap();
        drop(writer);

        assert!(matches!(
            store.open(id).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
    }

    #[tokio::test]
    async fn orphan_step_is_corrupt() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer
            .append(vec![Record::TurnStep {
                _definition: None,
                step: Arc::new(Step::default()),
            }])
            .await
            .unwrap();
        drop(writer);

        assert!(matches!(
            store.open(id).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
    }

    #[tokio::test]
    async fn checkpoint_inside_open_turn_is_corrupt() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.open_new(SessionIdentity::root(id)).await.unwrap();
        writer
            .commit_step(
                Some(TurnStart {
                    id: ash_core::TurnId::from_u128(1),
                    input: Input::user("inspect"),
                }),
                Arc::new(Step::default()),
            )
            .await
            .unwrap();
        writer
            .checkpoint("invalid boundary".to_string())
            .await
            .unwrap();
        drop(writer);

        assert!(matches!(
            store.open(id).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
    }

    #[tokio::test]
    async fn init_record_has_a_fixed_read_bound() {
        let directory = TempDir::new().unwrap();
        let id = SessionId::new();
        let path = directory.path().join(session_filename(id));
        tokio::fs::write(&path, vec![b'x'; MAX_INIT_RECORD_BYTES + 1])
            .await
            .unwrap();

        assert!(matches!(
            read_init(&path).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
        assert!(matches!(
            JsonlSessionStore::new(directory.path()).open(id).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
    }
}
