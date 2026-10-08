use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

use ash_core::{
    AcceptedInput, Conversation, DeliveryId, Input, SessionId, SessionIdentity, SessionInput,
    SessionOutput, SessionStats, SessionSummary, Step, StorageError, Turn, TurnId, TurnResult,
    TurnStats,
};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};

const MAX_SESSION_TITLE_CHARS: usize = 160;
const UNTITLED_CHAT: &str = "Untitled chat";

#[derive(Debug)]
pub(crate) struct StoredSession {
    pub(crate) title: String,
    pub(crate) config: crate::AgentConfig,
    pub(crate) identity: SessionIdentity,
    pub(crate) conversation: Conversation,
    pub(crate) queue: VecDeque<AcceptedInput>,
    pub(crate) deliveries: HashMap<SessionId, DeliveryCursor>,
    pub(crate) outputs: VecDeque<SessionOutput>,
    pub(crate) last_turn: Option<(TurnId, ash_core::ExecutionStatus)>,
}

#[derive(Debug)]
pub(crate) struct OpenedSession {
    pub(crate) session: StoredSession,
    pub(crate) writer: SessionWriter,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DeliveryCursor {
    pub(crate) sequence: u64,
    pub(crate) turn: TurnId,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Record {
    InputAccepted {
        accepted: AcceptedInput,
    },
    ResultDelivered {
        id: DeliveryId,
    },
    Config {
        config: crate::AgentConfig,
    },
    Init {
        config: crate::AgentConfig,
        identity: SessionIdentity,
        created_at: DateTime<Utc>,
        title: String,
    },
    TurnStart {
        id: TurnId,
        input: SessionInput,
    },
    TurnStep {
        step: Arc<Step>,
    },
    TurnEnd {
        result: TurnResult,
        stats: TurnStats,
        summary: Option<String>,
        output: Option<DeliveryId>,
    },
    Usage {
        stats: TurnStats,
    },
    Checkpoint {
        summary: String,
        archived_stats: SessionStats,
    },
}

pub(crate) struct TurnStart {
    pub(crate) id: TurnId,
    pub(crate) input: SessionInput,
}

#[derive(Debug)]
pub(crate) struct SessionWriter {
    initial_title: Option<String>,
    initial_config: crate::AgentConfig,
    path: PathBuf,
    identity: SessionIdentity,
    file: Option<tokio::fs::File>,
    failed: bool,
    #[cfg(test)]
    fail_next_append: bool,
}

impl SessionWriter {
    #[cfg(test)]
    pub(crate) fn fail_next_append(&mut self) {
        self.fail_next_append = true;
    }

    /// Discard a newly created fork journal while retaining its writer lock.
    pub(crate) async fn discard(self) -> Result<(), ash_core::AshError> {
        if self.file.is_some() {
            remove_journal(&self.path).await?;
        }
        Ok(())
    }

    pub(crate) fn is_failed(&self) -> bool {
        self.failed
    }

    fn new(
        directory: &Path,
        identity: SessionIdentity,
        config: crate::AgentConfig,
        title: Option<String>,
    ) -> Self {
        Self {
            initial_title: title,
            initial_config: config,
            path: directory.join(session_filename(identity.id())),
            identity,
            file: None,
            failed: false,
            #[cfg(test)]
            fail_next_append: false,
        }
    }

    fn existing(
        path: PathBuf,
        identity: SessionIdentity,
        config: crate::AgentConfig,
        file: tokio::fs::File,
    ) -> Self {
        Self {
            initial_title: None,
            initial_config: config,
            path,
            identity,
            file: Some(file),
            failed: false,
            #[cfg(test)]
            fail_next_append: false,
        }
    }

    pub(crate) async fn initialize(&mut self, title: &Input) -> Result<(), ash_core::AshError> {
        self.append_with_title(Vec::new(), Some(title)).await
    }

    pub(crate) async fn accept(
        &mut self,
        accepted: AcceptedInput,
    ) -> Result<(), ash_core::AshError> {
        let title = Input::user(accepted.input.text());
        self.append_with_title(vec![Record::InputAccepted { accepted }], Some(&title))
            .await
    }

    pub(crate) async fn start(&mut self, start: TurnStart) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::from(start)]).await
    }

    pub(crate) async fn delivered(&mut self, id: DeliveryId) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::ResultDelivered { id }]).await
    }

    #[cfg(test)]
    async fn commit_turn(
        &mut self,
        turn: Arc<Turn>,
        summary: Option<String>,
    ) -> Result<(), ash_core::AshError> {
        let mut records = turn_records(turn.as_ref(), summary);
        if !self.identity.is_root() {
            let sequence = match &mut self.file {
                Some(file) => {
                    replay_file(file, &self.path)
                        .await?
                        .session
                        .conversation
                        .stats()
                        .turns
                        + 1
                }
                None => 1,
            };
            if let Some(Record::TurnEnd { output, .. }) = records.last_mut() {
                *output = Some(DeliveryId {
                    session: self.identity.id(),
                    sequence,
                });
            }
        }
        self.append(records).await
    }

    pub(crate) async fn commit_step(&mut self, step: Arc<Step>) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::TurnStep { step }]).await
    }

    pub(crate) async fn finish_turn(
        &mut self,
        result: TurnResult,
        stats: TurnStats,
        summary: Option<String>,
        output: Option<DeliveryId>,
    ) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::TurnEnd {
            result,
            stats,
            summary,
            output,
        }])
        .await
    }

    pub(crate) async fn configure(
        &mut self,
        config: crate::AgentConfig,
    ) -> Result<(), ash_core::AshError> {
        if self.file.is_none() && !self.failed {
            self.initial_config = config;
            Ok(())
        } else {
            self.append(vec![Record::Config { config }]).await
        }
    }

    #[cfg(test)]
    pub(crate) async fn checkpoint(
        &mut self,
        summary: String,
        archived_stats: SessionStats,
    ) -> Result<(), ash_core::AshError> {
        self.append(vec![Record::Checkpoint {
            summary,
            archived_stats,
        }])
        .await
    }

    pub(crate) async fn checkpoint_with_usage(
        &mut self,
        summary: String,
        usage: TurnStats,
        archived_stats: SessionStats,
    ) -> Result<(), ash_core::AshError> {
        self.append(vec![
            Record::Usage { stats: usage },
            Record::Checkpoint {
                summary,
                archived_stats,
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
        let mut records = conversation
            .summary()
            .map(|summary| Record::Checkpoint {
                summary: summary.to_string(),
                archived_stats: conversation.archived_stats(),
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
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_append) {
            return Err(StorageError::Io(std::io::Error::other("injected append failure")).into());
        }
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
                    Record::TurnStart { input, .. } => Some(input.input()),
                    Record::Config { .. }
                    | Record::InputAccepted { .. }
                    | Record::ResultDelivered { .. }
                    | Record::Init { .. }
                    | Record::TurnStep { .. }
                    | Record::TurnEnd { .. }
                    | Record::Usage { .. }
                    | Record::Checkpoint { .. } => None,
                })
                .or_else(|| title.cloned());
            let Some(first_input) = first_input else {
                return Err(corrupt("a new session must start with a turn"));
            };
            encode(
                &mut data,
                &Record::Init {
                    config: self.initial_config.clone(),
                    identity: self.identity,
                    created_at: Utc::now(),
                    title: self
                        .initial_title
                        .clone()
                        .unwrap_or_else(|| input_title(&first_input)),
                },
            )?;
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
    .chain(
        turn.steps
            .iter()
            .cloned()
            .map(|step| Record::TurnStep { step }),
    )
    .chain(std::iter::once(Record::TurnEnd {
        result: turn.result.clone(),
        stats: turn.stats,
        summary,
        output: None,
    }))
    .collect()
}

pub(crate) struct JsonlSessionStore {
    directory: PathBuf,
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

    pub(crate) fn new_writer(
        &self,
        identity: SessionIdentity,
        config: crate::AgentConfig,
        title: Option<String>,
    ) -> SessionWriter {
        SessionWriter::new(&self.directory, identity, config, title)
    }

    pub(crate) async fn turn(
        &self,
        session: SessionId,
        id: TurnId,
    ) -> Result<Option<Arc<Turn>>, ash_core::AshError> {
        let path = self.directory.join(session_filename(session));
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(StorageError::from)?;
        let mut reader = BufReader::new(file);
        read_init_record(&mut reader, &path).await?;
        let mut line = Vec::new();
        let mut active = None::<OpenTurn>;
        while read_complete_line(&mut reader, &mut line).await?.is_some() {
            match decode(&line, &path)? {
                Record::TurnStart { id: turn_id, input } if turn_id == id => {
                    active = Some(OpenTurn {
                        id,
                        input,
                        steps: Vec::new(),
                    });
                }
                Record::TurnStep { step } => {
                    if let Some(active) = &mut active {
                        active.steps.push(step);
                    }
                }
                Record::TurnEnd { result, stats, .. } => {
                    if let Some(active) = active.take() {
                        return Ok(Some(active.finish(result, stats)));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    pub(crate) async fn delivery_turn(
        &self,
        session: SessionId,
        id: DeliveryId,
    ) -> Result<Option<TurnId>, ash_core::AshError> {
        let path = self.directory.join(session_filename(session));
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(StorageError::from)?;
        let mut reader = BufReader::new(file);
        read_init_record(&mut reader, &path).await?;
        let mut line = Vec::new();
        while read_complete_line(&mut reader, &mut line).await?.is_some() {
            if let Record::InputAccepted { accepted } = decode(&line, &path)? {
                if accepted.input.delivery_id() == Some(id) {
                    return Ok(Some(accepted.id));
                }
            }
        }
        Err(corrupt_at(
            &path,
            "accepted delivery is missing from journal",
            None,
        ))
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
        let mut replay = replay_file(&mut file, &path).await?;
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
        let mut writer = SessionWriter::existing(
            path,
            replay.session.identity,
            replay.session.config.clone(),
            file,
        );
        if let Some(turn) = replay.interrupted {
            let output = if replay.session.identity.is_root() {
                None
            } else {
                let sequence = replay
                    .session
                    .conversation
                    .stats()
                    .turns
                    .checked_add(1)
                    .ok_or_else(|| {
                        corrupt_at(&writer.path, "child result sequence exhausted", None)
                    })?;
                Some(SessionOutput::from_turn(session_id, sequence, &turn))
            };
            writer
                .finish_turn(
                    turn.result.clone(),
                    turn.stats,
                    None,
                    output.as_ref().map(|output| output.id),
                )
                .await?;
            if let Some(output) = output {
                replay.session.outputs.push_back(output);
            }
            replay.session.last_turn = Some((turn.id, (&turn.result).into()));
            replay.session.conversation.push(turn, None);
        }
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

    /// List saved root sessions, newest first.
    ///
    /// Sessions whose records cannot be read (corrupt or with a mismatched
    /// filename) are skipped so a single bad file does not hide every saved
    /// chat. Genuine I/O failures still surface as errors.
    pub(crate) async fn list_roots(&self) -> Result<Vec<SessionSummary>, ash_core::AshError> {
        let mut summaries = Vec::new();
        for path in self.session_paths().await? {
            let init = match read_init(&path).await {
                Ok(init) => init,
                Err(ash_core::AshError::Storage(
                    StorageError::Corrupt { .. } | StorageError::IdentityMismatch { .. },
                )) => continue,
                Err(error) => return Err(error),
            };
            if init.identity.is_root() {
                summaries.push(SessionSummary {
                    session_id: init.identity.id(),
                    title: init.title,
                    created_at: init
                        .created_at
                        .with_timezone(&Local)
                        .format("%Y-%m-%d %H:%M")
                        .to_string(),
                });
            }
        }
        Ok(summaries)
    }

    /// Remove only a journal known to have been created by a failed fork.
    pub(crate) async fn discard_fork(&self, id: SessionId) -> Result<(), ash_core::AshError> {
        let path = self.directory.join(session_filename(id));
        let _lock = match open_locked(&path).await {
            Ok(file) => file,
            Err(ash_core::AshError::Storage(StorageError::Io(error)))
                if error.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        remove_journal(&path).await
    }

    pub(crate) async fn delete_tree(
        &self,
        root_id: SessionId,
    ) -> Result<usize, ash_core::AshError> {
        let root_path = self.directory.join(session_filename(root_id));
        let mut paths = Vec::new();
        for path in self.session_paths().await? {
            let init = read_init(&path).await?;
            if init.identity.root_id() == root_id {
                paths.push(path);
            }
        }
        if tokio::fs::try_exists(&root_path)
            .await
            .map_err(StorageError::from)?
        {
            let root = read_init(&root_path).await?;
            if !root.identity.is_root() {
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
                    .map_err(StorageError::from)?;
                paths.push((modified, path));
            }
        }
        paths.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
        Ok(paths.into_iter().map(|(_, path)| path).collect())
    }
}

struct Init {
    config: crate::AgentConfig,
    identity: SessionIdentity,
    created_at: DateTime<Utc>,
    title: String,
}

struct OpenTurn {
    id: TurnId,
    input: SessionInput,
    steps: Vec<Arc<Step>>,
}

impl OpenTurn {
    fn finish(self, result: TurnResult, stats: TurnStats) -> Arc<Turn> {
        Arc::new(Turn {
            id: self.id,
            input: self.input,
            steps: self.steps,
            result,
            stats,
        })
    }
}

struct Replay {
    session: StoredSession,
    valid_len: u64,
    interrupted: Option<Arc<Turn>>,
}

struct SessionScan {
    init: Init,
    valid_len: u64,
    replay_offset: u64,
    archived_stats: SessionStats,
    queue: VecDeque<AcceptedInput>,
    deliveries: HashMap<SessionId, DeliveryCursor>,
    outputs: VecDeque<SessionOutput>,
    last_turn: Option<(TurnId, ash_core::ExecutionStatus)>,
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
        match decode(&line, path)? {
            Record::Config { .. }
            | Record::InputAccepted { .. }
            | Record::ResultDelivered { .. } => {}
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
                ..
            } => {
                let active = open
                    .take()
                    .ok_or_else(|| corrupt_at(path, "turn ends without starting", None))?;
                conversation.push(active.finish(result, stats), summary);
            }
            Record::Usage { stats } => conversation.record_usage(stats),
            Record::Checkpoint { summary, .. } => {
                conversation.compact(summary);
            }
        }
    }
    Ok(Replay {
        session: StoredSession {
            title: scan.init.title,
            config: scan.init.config,
            identity: scan.init.identity,
            conversation,
            queue: scan.queue,
            deliveries: scan.deliveries,
            outputs: scan.outputs,
            last_turn: scan.last_turn,
        },
        valid_len: scan.valid_len,
        interrupted: open
            .map(|active| active.finish(TurnResult::Interrupted, TurnStats::default())),
    })
}

struct ScanTurn {
    start: u64,
    id: TurnId,
    tool_calls: u64,
    last_text: Option<String>,
}

struct ScanState {
    scan: SessionScan,
    ids: HashSet<TurnId>,
    accepted: HashSet<TurnId>,
    totals: SessionStats,
    current: Option<ScanTurn>,
}

impl ScanState {
    fn validate(
        &mut self,
        record: &Record,
        offset: u64,
        path: &Path,
    ) -> Result<Option<u64>, ash_core::AshError> {
        match record {
            Record::InputAccepted { accepted } => {
                if accepted.input.is_empty()
                    || self.ids.contains(&accepted.id)
                    || !self.accepted.insert(accepted.id)
                {
                    return Err(corrupt_at(
                        path,
                        "invalid or duplicate accepted input",
                        None,
                    ));
                }
                Ok(None)
            }
            Record::ResultDelivered { .. } => Ok(None),
            Record::Config { .. } if self.current.is_some() => Err(corrupt_at(
                path,
                "configuration appears inside open turn",
                None,
            )),
            Record::Config { .. } => Ok(None),
            Record::Init { .. } => Err(corrupt_at(
                path,
                "Init record appears after the first line",
                None,
            )),
            Record::TurnStart { id, .. } => {
                if self.current.is_some() {
                    return Err(corrupt_at(
                        path,
                        "turn starts before previous turn ends",
                        None,
                    ));
                }
                if !self.ids.insert(*id) {
                    return Err(corrupt_at(path, "duplicate turn id", None));
                }
                Ok(None)
            }
            Record::TurnStep { .. } => {
                if self.current.is_none() {
                    return Err(corrupt_at(path, "turn step appears outside a turn", None));
                }
                Ok(None)
            }
            Record::TurnEnd { summary, .. } => {
                let start = self
                    .current
                    .as_ref()
                    .ok_or_else(|| corrupt_at(path, "turn ends without starting", None))?
                    .start;
                validate_summary(summary.as_deref(), path)?;
                Ok(summary.is_some().then_some(start))
            }
            Record::Usage { .. } if self.current.is_some() => {
                Err(corrupt_at(path, "usage appears inside open turn", None))
            }
            Record::Usage { .. } => Ok(None),
            Record::Checkpoint { summary, .. } => {
                if self.current.is_some() {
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
    fn new(init: Init, valid_len: u64) -> Self {
        Self {
            scan: SessionScan {
                init,
                valid_len,
                replay_offset: valid_len,
                archived_stats: SessionStats::ZERO,
                queue: VecDeque::new(),
                deliveries: HashMap::new(),
                outputs: VecDeque::new(),
                last_turn: None,
            },
            ids: HashSet::new(),
            accepted: HashSet::new(),
            totals: SessionStats::ZERO,
            current: None,
        }
    }

    /// Apply one complete record without filesystem IO.
    fn apply(
        &mut self,
        record: Record,
        read: usize,
        path: &Path,
    ) -> Result<(), ash_core::AshError> {
        let offset = self.scan.valid_len;
        if let Some(boundary) = self.validate(&record, offset, path)? {
            self.scan.replay_offset = boundary;
            self.scan.archived_stats = self.totals;
        }
        match record {
            Record::InputAccepted { accepted } => self.accept(accepted, path)?,
            Record::ResultDelivered { id } => self.acknowledge(id, path)?,
            Record::Config { config } => self.scan.init.config = config,
            Record::TurnStart { id, input } => self.start_turn(id, input, path)?,
            Record::TurnStep { step } => self.push_step(&step, path)?,
            Record::TurnEnd {
                stats,
                output,
                result,
                ..
            } => self.finish_turn(stats, output, result, path)?,
            Record::Usage { stats } => self.totals.usage = self.totals.usage.saturating_add(stats),
            Record::Checkpoint { archived_stats, .. } => {
                self.totals = archived_stats;
                self.scan.archived_stats = archived_stats;
            }
            Record::Init { .. } => {
                return Err(corrupt_at(
                    path,
                    "Init record appears after the first line",
                    None,
                ))
            }
        }
        self.scan.valid_len += read as u64;
        Ok(())
    }

    fn acknowledge(&mut self, id: DeliveryId, path: &Path) -> Result<(), ash_core::AshError> {
        let front = self
            .scan
            .outputs
            .front()
            .ok_or_else(|| corrupt_at(path, "delivery acknowledgement without result", None))?;
        if front.id != id {
            return Err(corrupt_at(
                path,
                "results must be acknowledged in order",
                None,
            ));
        }
        self.scan.outputs.pop_front();
        Ok(())
    }

    fn start_turn(
        &mut self,
        id: TurnId,
        input: SessionInput,
        path: &Path,
    ) -> Result<(), ash_core::AshError> {
        if let Some(accepted) = self.scan.queue.pop_front() {
            if accepted.id != id || accepted.input != input {
                return Err(corrupt_at(path, "turn starts out of input order", None));
            }
        }
        self.current = Some(ScanTurn {
            start: self.scan.valid_len,
            id,
            tool_calls: 0,
            last_text: None,
        });
        Ok(())
    }

    fn push_step(&mut self, step: &Step, path: &Path) -> Result<(), ash_core::AshError> {
        let current = self
            .current
            .as_mut()
            .ok_or_else(|| corrupt_at(path, "turn step appears outside a turn", None))?;
        if !self.scan.init.identity.is_root() {
            if let Some(text) = step
                .items
                .iter()
                .filter_map(ash_core::Item::text)
                .rfind(|text| !text.trim().is_empty())
            {
                current.last_text = Some(text.to_string());
            }
        }
        current.tool_calls = current
            .tool_calls
            .saturating_add(step.tool_calls().count() as u64);
        Ok(())
    }

    fn accept(&mut self, accepted: AcceptedInput, path: &Path) -> Result<(), ash_core::AshError> {
        if let Some(id) = accepted.input.delivery_id() {
            let previous = self
                .scan
                .deliveries
                .get(&id.session)
                .map_or(0, |cursor| cursor.sequence);
            if Some(id.sequence) != previous.checked_add(1) {
                return Err(corrupt_at(
                    path,
                    "result delivery is duplicate or out of order",
                    None,
                ));
            }
            self.scan.deliveries.insert(
                id.session,
                DeliveryCursor {
                    sequence: id.sequence,
                    turn: accepted.id,
                },
            );
        }
        self.scan.queue.push_back(accepted);
        Ok(())
    }

    fn finish_turn(
        &mut self,
        stats: TurnStats,
        output: Option<DeliveryId>,
        result: TurnResult,
        path: &Path,
    ) -> Result<(), ash_core::AshError> {
        let identity = self.scan.init.identity;
        if output.is_some() == identity.is_root() {
            return Err(corrupt_at(
                path,
                "terminal output must match session role",
                None,
            ));
        }
        let current = self
            .current
            .take()
            .ok_or_else(|| corrupt_at(path, "missing result turn", None))?;
        if let Some(output) = output {
            if output.session != identity.id()
                || Some(output.sequence) != self.totals.turns.checked_add(1)
            {
                return Err(corrupt_at(path, "invalid child result identity", None));
            }
            self.scan.outputs.push_back(SessionOutput::from_result(
                output,
                current.id,
                &result,
                current.last_text.as_deref(),
            ));
        }
        self.scan.last_turn = Some((current.id, (&result).into()));
        self.totals = self.totals.saturating_add(SessionStats {
            turns: 1,
            usage: stats,
            completed_tool_calls: current.tool_calls,
        });
        Ok(())
    }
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
    let (init, read) = read_init_record(&mut reader, path).await?;
    let mut state = ScanState::new(init, read as u64);
    while let Some(read) = read_complete_line(&mut reader, &mut line).await? {
        state.apply(decode(&line, path)?, read, path)?;
    }
    Ok(state.scan)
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
    let file = tokio::fs::File::open(path)
        .await
        .map_err(StorageError::from)?;
    let mut reader = BufReader::new(file);
    read_init_record(&mut reader, path)
        .await
        .map(|(init, _)| init)
}

async fn read_init_record(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    path: &Path,
) -> Result<(Init, usize), ash_core::AshError> {
    let mut line = Vec::new();
    let read = read_complete_line(reader, &mut line)
        .await?
        .ok_or_else(|| corrupt_at(path, "missing complete Init record", None))?;
    Ok((init_from_record(decode(&line, path)?, path)?, read))
}

fn init_from_record(record: Record, path: &Path) -> Result<Init, ash_core::AshError> {
    match record {
        Record::Init {
            config,
            identity,
            created_at,
            title,
        } if !title.trim().is_empty() => {
            let expected = canonical_session_id(path)
                .ok_or_else(|| corrupt_at(path, "invalid session filename", None))?;
            if identity.id() != expected {
                return Err(StorageError::IdentityMismatch {
                    expected,
                    actual: identity.id(),
                }
                .into());
            }
            Ok(Init {
                config,
                identity,
                created_at,
                title,
            })
        }
        Record::Init { .. } => Err(corrupt_at(path, "Init.title cannot be empty", None)),
        Record::Config { .. }
        | Record::InputAccepted { .. }
        | Record::ResultDelivered { .. }
        | Record::TurnStart { .. }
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

async fn remove_journal(path: &Path) -> Result<(), ash_core::AshError> {
    tokio::fs::remove_file(path)
        .await
        .map_err(StorageError::from)?;
    if let Some(directory) = path.parent() {
        sync_directory(directory).await?;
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
    let path = path.to_path_buf();
    let file = tokio::task::spawn_blocking(move || {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).append(true);
        if create_new {
            options.create_new(true);
        }
        let file = options.open(&path).map_err(StorageError::from)?;
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => StorageError::AlreadyOpen {
                path: path.display().to_string(),
            },
            std::fs::TryLockError::Error(error) => StorageError::Io(error),
        })?;
        Ok::<_, StorageError>(file)
    })
    .await
    .map_err(|error| {
        StorageError::Io(std::io::Error::other(format!(
            "journal open task failed: {error}"
        )))
    })??;
    Ok(tokio::fs::File::from_std(file))
}

fn session_filename(session_id: SessionId) -> String {
    format!("{session_id}.jsonl")
}

fn canonical_session_id(path: &Path) -> Option<SessionId> {
    if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
        return None;
    }
    let id = path.file_stem()?.to_str()?.parse().ok()?;
    (path.file_name()?.to_str()? == session_filename(id)).then_some(id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{
        Content, Item, Step, StopReason, ToolCall, ToolCallId, ToolOutput, TurnResult, TurnStats,
    };
    use tempfile::TempDir;

    fn test_config() -> crate::AgentConfig {
        crate::Agent::new(ash_core::ModelId::new("test"), Vec::new()).config()
    }

    #[tokio::test]
    async fn rejects_records_with_unknown_fields() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let expected = tool_turn(1);
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(0, "first"), None).await.unwrap();
        writer.configure(test_config()).await.unwrap();
        writer.record_usage(TurnStats::default()).await.unwrap();
        writer
            .checkpoint("earlier turns".into(), stats(1))
            .await
            .unwrap();
        writer.commit_turn(expected.clone(), None).await.unwrap();
        drop(writer);

        let path = directory.path().join(session_filename(id));
        let data = tokio::fs::read_to_string(&path).await.unwrap();
        let records = data
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        for index in 0..records.len() {
            let mut invalid = records.clone();
            invalid[index]["future_field"] = serde_json::json!({"nested": [1, true]});
            let data = invalid
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            tokio::fs::write(&path, data).await.unwrap();
            assert!(store.open(id).await.is_err(), "record {index}");
        }

        assert!(decode(br#"{"type":"future_record"}"#, &path).is_err());
        assert!(decode(br#"{"type":"turn_start","id":1}"#, &path).is_err());
    }

    #[test]
    fn rejects_unknown_fields_in_nested_session_data() {
        let config = crate::Agent::new(ash_core::ModelId::new("test"), Vec::new())
            .with_profile(crate::Profile::builtin("default").unwrap())
            .unwrap()
            .config();
        let records = [
            (
                Record::Init {
                    config,
                    identity: SessionIdentity::root(SessionId::new()),
                    created_at: Utc::now(),
                    title: "test".into(),
                },
                vec!["/config", "/config/profile", "/identity"],
            ),
            (
                Record::TurnStart {
                    id: TurnId::new(),
                    input: Input {
                        content: vec![Content::Image {
                            media_type: "image/png".into(),
                            data: vec![1].into(),
                        }],
                    }
                    .into(),
                },
                vec!["/input", "/input/input", "/input/input/content/0/Image"],
            ),
            (
                Record::TurnStep {
                    step: Arc::new(Step {
                        items: vec![
                            Item::Thought {
                                text: "reasoning".into(),
                                elapsed_seconds: 1,
                            },
                            Item::ToolCall(ToolCall {
                                id: ToolCallId::new(),
                                name: "read".into(),
                                arguments: serde_json::json!({}),
                                result: Ok(ToolOutput::from("read output")),
                            }),
                        ],
                    }),
                },
                vec![
                    "/step",
                    "/step/items/0/Thought",
                    "/step/items/1/ToolCall",
                    "/step/items/1/ToolCall/result/Ok",
                ],
            ),
            (
                Record::Checkpoint {
                    summary: "summary".into(),
                    archived_stats: SessionStats::ZERO,
                },
                vec!["/archived_stats", "/archived_stats/usage"],
            ),
        ];
        let path = Path::new("session.jsonl");
        for (record, pointers) in records {
            let record = serde_json::to_value(record).unwrap();
            assert!(decode(&serde_json::to_vec(&record).unwrap(), path).is_ok());
            for pointer in pointers {
                let mut invalid = record.clone();
                invalid
                    .pointer_mut(pointer)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .insert("future_field".into(), serde_json::Value::Null);
                assert!(
                    decode(&serde_json::to_vec(&invalid).unwrap(), path).is_err(),
                    "{pointer}"
                );
            }
        }
    }

    #[tokio::test]
    async fn failed_initial_append_keeps_the_writer_unusable() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path().join("sessions"));
        let mut writer =
            store.new_writer(SessionIdentity::root(SessionId::new()), test_config(), None);
        tokio::fs::write(store.directory(), b"not a directory")
            .await
            .unwrap();
        assert!(writer.commit_turn(turn(0, "first"), None).await.is_err());
        assert!(writer.configure(test_config()).await.is_err());
        assert_eq!(
            tokio::fs::read(store.directory()).await.unwrap(),
            b"not a directory"
        );
    }

    #[tokio::test]
    async fn configuration_survives_checkpoint_and_interrupted_turn() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        let agent = crate::Agent::new(ash_core::ModelId::new("first"), Vec::new());
        writer.configure(agent.config()).await.unwrap();
        writer.commit_turn(turn(0, "first"), None).await.unwrap();
        let updated = agent
            .with_model(ash_core::ModelId::new("second"))
            .with_max_context_tokens(32000)
            .config();
        writer.configure(updated.clone()).await.unwrap();
        writer
            .checkpoint("earlier conversation".into(), stats(1))
            .await
            .unwrap();
        writer
            .start(TurnStart {
                id: TurnId::new(),
                input: "interrupted".into(),
            })
            .await
            .unwrap();
        writer
            .commit_step(Arc::new(Step { items: Vec::new() }))
            .await
            .unwrap();
        drop(writer);

        let opened = store.open(id).await.unwrap().unwrap();
        assert_eq!(opened.session.config, updated);
        assert_eq!(
            opened.session.conversation.summary(),
            Some("earlier conversation")
        );
        assert_eq!(
            opened.session.conversation.turns()[0].result,
            TurnResult::Interrupted
        );
    }

    #[tokio::test]
    async fn input_titles_survive_compaction_and_interrupted_turn_recovery() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        // Metadata alone must not create an empty resumable conversation.
        assert!(store.list_roots().await.unwrap().is_empty());
        writer
            .commit_turn(turn(1, "fallback input"), None)
            .await
            .unwrap();
        writer.checkpoint("summary".into(), stats(1)).await.unwrap();
        writer
            .append(vec![Record::TurnStart {
                id: TurnId::from_u128(2),
                input: "unfinished".into(),
            }])
            .await
            .unwrap();
        drop(writer);
        assert_eq!(store.list_roots().await.unwrap()[0].title, "fallback input");
        for _ in 0..2 {
            let opened = store.open(id).await.unwrap().unwrap();
            assert_eq!(opened.session.title, "fallback input");
            assert_eq!(opened.session.conversation.summary(), Some("summary"));
            assert_eq!(
                opened.session.conversation.turns()[0].result,
                TurnResult::Interrupted
            );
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
            let mut writer = store.new_writer(identity, test_config(), None);
            writer.commit_turn(turn(1, input), None).await.unwrap();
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
    }

    #[tokio::test]
    async fn delete_child_checks_identity_before_removing_session() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let root = SessionIdentity::root(SessionId::new());
        let child = root.child();
        let mut writer = store.new_writer(child, test_config(), None);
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

    fn stats(turns: u64) -> SessionStats {
        SessionStats {
            turns,
            ..SessionStats::ZERO
        }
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
    async fn mismatched_filename_fails_operations_but_is_skipped_when_listing() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let identity = SessionIdentity::root(SessionId::new());
        let filename_id = SessionId::new();
        let mut writer = store.new_writer(identity, test_config(), None);
        writer.commit_turn(turn(1, "hello"), None).await.unwrap();
        drop(writer);
        let path = directory.path().join(session_filename(filename_id));
        tokio::fs::rename(
            directory.path().join(session_filename(identity.id())),
            &path,
        )
        .await
        .unwrap();
        let data = tokio::fs::read(&path).await.unwrap();
        assert!(matches!(
            store.open(filename_id).await,
            Err(ash_core::AshError::Storage(StorageError::IdentityMismatch { expected, actual }))
                if expected == filename_id && actual == identity.id()
        ));
        assert!(store.list_roots().await.unwrap().is_empty());

        assert!(store.delete_tree(identity.root_id()).await.is_err());
        assert_eq!(tokio::fs::read(&path).await.unwrap(), data);
    }

    #[tokio::test]
    async fn listing_only_includes_canonical_session_filenames() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id: SessionId = "abcdef00-0000-4000-8000-000000000001".parse().unwrap();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(1, "hello"), None).await.unwrap();
        drop(writer);
        let path = directory.path().join(session_filename(id));
        for name in [
            id.to_string().to_uppercase(),
            id.to_string().replace('-', ""),
        ] {
            tokio::fs::copy(&path, directory.path().join(format!("{name}.jsonl")))
                .await
                .unwrap();
        }
        let listed = store.list_roots().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].session_id, id);
        assert!(store.open(id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn root_commit_is_init_start_then_end() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);

        writer.commit_turn(turn(1, "hello"), None).await.unwrap();

        let data = tokio::fs::read_to_string(directory.path().join(session_filename(id)))
            .await
            .unwrap();
        let lines = data.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 3);
        let init = serde_json::from_str::<serde_json::Value>(lines[0]).unwrap();
        assert_eq!(init["type"], "init");
        assert_eq!(init["title"], "hello");
        assert_eq!(init["config"], serde_json::to_value(test_config()).unwrap());
        assert!(serde_json::from_value::<DateTime<Utc>>(init["created_at"].clone()).is_ok());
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
                        data: vec![1, 2, 3].into(),
                    },
                ],
            }
            .into(),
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
                                data: vec![4, 5, 6].into(),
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer
            .commit_turn(Arc::clone(&expected), None)
            .await
            .unwrap();
        drop(writer);

        let stored = store.load(id).await.unwrap().unwrap();

        assert_eq!(stored.conversation.turns(), &[expected]);
    }

    #[tokio::test]
    async fn checkpoint_replays_after_all_existing_turns() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer
            .checkpoint("all turns".to_string(), stats(1))
            .await
            .unwrap();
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
        let mut fork_writer = store.new_writer(SessionIdentity::root(fork_id), test_config(), None);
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
                writer
                    .checkpoint("manual summary".into(), expected.stats())
                    .await
                    .unwrap();
                expected.compact("manual summary".into());
            }
        }
        // A persisted step without TurnEnd must not contribute to totals.
        writer
            .start(TurnStart {
                id: TurnId::from_u128(5),
                input: Input::user("unfinished").into(),
            })
            .await
            .unwrap();
        writer
            .commit_step(tool_turn(5).steps[0].clone())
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
        let mut writer = store.new_writer(SessionIdentity::root(fork_id), test_config(), None);
        writer.seed(&fork, &input).await.unwrap();
        writer
            .checkpoint("fork compacted".into(), fork.stats())
            .await
            .unwrap();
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer
            .checkpoint("first summary".to_string(), stats(1))
            .await
            .unwrap();
        writer.commit_turn(turn(2, "second"), None).await.unwrap();
        writer
            .checkpoint("latest summary".to_string(), stats(2))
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
    async fn open_turn_is_settled_as_interrupted_without_losing_completed_tools() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let step = Arc::new(tool_turn(1).steps[0].clone());
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(0, "complete"), None).await.unwrap();
        writer
            .start(TurnStart {
                id: ash_core::TurnId::from_u128(1),
                input: Input::user("inspect").into(),
            })
            .await
            .unwrap();
        writer.commit_step(Arc::clone(&step)).await.unwrap();
        drop(writer);

        let opened = store.open(id).await.unwrap().unwrap();
        assert_eq!(
            opened.session.conversation.turns()[0].input.text(),
            "complete"
        );
        assert_eq!(
            opened.session.conversation.turns()[1].result,
            TurnResult::Interrupted
        );
        assert_eq!(
            opened.session.conversation.turns()[1].completed_tool_calls(),
            1
        );
        drop(opened);

        let records = tokio::fs::read_to_string(directory.path().join(session_filename(id)))
            .await
            .unwrap();
        assert_eq!(records.lines().count(), 6);
    }

    #[tokio::test]
    async fn incomplete_tail_is_truncated_on_open() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(1, "hello"), None).await.unwrap();
        drop(writer);
        let path = directory.path().join(session_filename(id));
        let data = tokio::fs::read(&path).await.unwrap();
        for suffix in [b"not-json\n".as_slice(), b"\n"] {
            tokio::fs::write(&path, [&data, suffix].concat())
                .await
                .unwrap();
            assert!(matches!(
                store.open(id).await,
                Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
            ));
        }
        tokio::fs::write(&path, [b"\n".as_slice(), &data].concat())
            .await
            .unwrap();
        assert!(store.open(id).await.is_err());
        assert!(store.list_roots().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn corrupt_session_is_skipped_without_hiding_valid_ones() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let valid = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(valid), test_config(), None);
        writer.commit_turn(turn(1, "hello"), None).await.unwrap();
        drop(writer);
        let corrupt = SessionId::new();
        let corrupt_path = directory.path().join(session_filename(corrupt));
        let data = tokio::fs::read(directory.path().join(session_filename(valid)))
            .await
            .unwrap();
        tokio::fs::write(&corrupt_path, [b"\n".as_slice(), &data].concat())
            .await
            .unwrap();

        let listed = store.list_roots().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].session_id, valid);
    }

    #[tokio::test]
    async fn duplicate_turn_id_is_corrupt() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let id = SessionId::new();
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer.commit_turn(turn(1, "first"), None).await.unwrap();
        writer
            .append(vec![Record::TurnStep {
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
        let mut writer = store.new_writer(SessionIdentity::root(id), test_config(), None);
        writer
            .start(TurnStart {
                id: ash_core::TurnId::from_u128(1),
                input: Input::user("inspect").into(),
            })
            .await
            .unwrap();
        writer.commit_step(Arc::new(Step::default())).await.unwrap();
        writer
            .checkpoint("invalid boundary".to_string(), SessionStats::ZERO)
            .await
            .unwrap();
        drop(writer);

        assert!(matches!(
            store.open(id).await,
            Err(ash_core::AshError::Storage(StorageError::Corrupt { .. }))
        ));
    }

    #[tokio::test]
    async fn accepted_inputs_survive_an_interrupted_turn_in_the_same_journal() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let identity = SessionIdentity::root(SessionId::new());
        let first = AcceptedInput {
            id: TurnId::new(),
            input: "first".into(),
        };
        let second = AcceptedInput {
            id: TurnId::new(),
            input: "second".into(),
        };
        let mut writer = store.new_writer(identity, test_config(), None);
        writer.accept(first.clone()).await.unwrap();
        assert_eq!(store.list_roots().await.unwrap()[0].title, "first");
        writer
            .start(TurnStart {
                id: first.id,
                input: first.input.clone(),
            })
            .await
            .unwrap();
        writer
            .commit_step(tool_turn(1).steps[0].clone())
            .await
            .unwrap();
        writer.accept(second.clone()).await.unwrap();
        drop(writer);
        let opened = store.open(identity.id()).await.unwrap().unwrap();
        assert_eq!(opened.session.queue, VecDeque::from([second.clone()]));
        let turn = &opened.session.conversation.turns()[0];
        assert_eq!(turn.id, first.id);
        assert_eq!(turn.result, TurnResult::Interrupted);
        assert_eq!(turn.completed_tool_calls(), 1);
        drop(opened);
        let opened = store.open(identity.id()).await.unwrap().unwrap();
        assert_eq!(opened.session.queue, VecDeque::from([second]));
        assert_eq!(opened.session.conversation.turns().len(), 1);
    }

    #[tokio::test]
    async fn acceptance_without_execution_is_resumable() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let identity = SessionIdentity::root(SessionId::new());
        let accepted = AcceptedInput {
            id: TurnId::new(),
            input: "queued".into(),
        };
        let mut writer = store.new_writer(identity, test_config(), None);
        writer.accept(accepted.clone()).await.unwrap();
        drop(writer);
        let opened = store.open(identity.id()).await.unwrap().unwrap();
        assert_eq!(opened.session.queue, VecDeque::from([accepted]));
        assert!(opened.session.conversation.turns().is_empty());
    }

    #[tokio::test]
    async fn pending_child_result_is_reconstructed_across_checkpoints_and_acknowledged_durably() {
        let directory = TempDir::new().unwrap();
        let store = JsonlSessionStore::new(directory.path());
        let identity = SessionIdentity::root(SessionId::new()).child();
        let accepted = AcceptedInput {
            id: TurnId::new(),
            input: "task".into(),
        };
        let delivery = DeliveryId {
            session: identity.id(),
            sequence: 1,
        };
        let mut writer = store.new_writer(identity, test_config(), None);
        writer.accept(accepted.clone()).await.unwrap();
        writer
            .start(TurnStart {
                id: accepted.id,
                input: accepted.input,
            })
            .await
            .unwrap();
        writer
            .commit_step(Arc::new(Step {
                items: vec![Item::Text("full result".into())],
            }))
            .await
            .unwrap();
        writer
            .finish_turn(
                TurnResult::Stopped(StopReason::EndTurn),
                TurnStats::default(),
                None,
                Some(delivery),
            )
            .await
            .unwrap();
        writer.checkpoint("summary".into(), stats(1)).await.unwrap();
        drop(writer);
        let mut opened = store.open(identity.id()).await.unwrap().unwrap();
        assert!(opened.session.conversation.turns().is_empty());
        assert_eq!(opened.session.outputs[0].id, delivery);
        assert_eq!(opened.session.outputs[0].text, "full result");
        opened.writer.delivered(delivery).await.unwrap();
        drop(opened);
        let opened = store.open(identity.id()).await.unwrap().unwrap();
        assert!(opened.session.outputs.is_empty());
        assert_eq!(opened.session.conversation.stats().turns, 1);
        assert_eq!(
            opened.session.last_turn,
            Some((accepted.id, ash_core::ExecutionStatus::Stopped))
        );
    }

    #[ignore]
    #[tokio::test]
    async fn scan_external_directory() {
        let Ok(dir) = std::env::var("ASH_SCAN_DIR") else {
            return;
        };
        let store = JsonlSessionStore::new(std::path::PathBuf::from(&dir));
        let mut entries = tokio::fs::read_dir(&dir).await.unwrap();
        let (mut total, mut bad) = (0usize, 0usize);
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let path = entry.path();
            let Some(id) = canonical_session_id(&path) else {
                continue;
            };
            total += 1;
            if let Err(error) = store.load(id).await {
                bad += 1;
                println!("FAIL\t{}\t{error}", path.display());
            }
        }
        println!("SCAN_TOTAL={total} SCAN_BAD={bad}");
    }
}
