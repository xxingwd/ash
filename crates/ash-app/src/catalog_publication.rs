//! Directory projection owned by the same writer as the selected branches.
use super::*;
use crate::Project;

// Snapshots are delivered once, outside the bounded event mailbox.
const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogEvent {
    BotsUpdated,
    BotSessionsUpdated {
        sessions: Vec<Arc<SessionSummary>>,
        removed: Vec<SessionId>,
    },
    SchedulesUpdated {
        bot_id: SessionId,
    },
    ArchivesInvalidated,
    ProjectsUpdated(Arc<[Project]>),
    SessionsUpdated {
        sessions: Vec<Arc<SessionSummary>>,
        removed: Vec<SessionId>,
    },
}

#[derive(Clone)]
pub struct CatalogSnapshot {
    pub watch_id: WatchId,
    pub projects: Arc<[Project]>,
    pub sessions: Arc<[Arc<SessionSummary>]>,
    pub bots: Arc<[Arc<SessionSummary>]>,
}

pub struct OpeningCatalog {
    snapshot: CatalogSnapshot,
    stream: Watch<CatalogEvent>,
}

impl Watch<CatalogEvent> {
    pub(crate) fn id(&self) -> WatchId {
        self.watch_id
    }
}

impl CatalogSnapshot {
    pub(crate) fn new(
        watch_id: WatchId,
        projects: Vec<Project>,
        sessions: Vec<Arc<SessionSummary>>,
        bots: Vec<Arc<SessionSummary>>,
    ) -> Result<Self> {
        let bytes = sessions
            .iter()
            .chain(&bots)
            .map(|row| RECORD_BYTES + row.bytes())
            .sum::<usize>()
            + projects
                .iter()
                .map(|p| {
                    RECORD_BYTES
                        + p.directory.as_os_str().len()
                        + p.name.as_ref().map_or(0, String::len)
                })
                .sum::<usize>();
        if bytes > MAX_CATALOG_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        Ok(Self {
            watch_id,
            projects: projects.into(),
            sessions: sessions.into(),
            bots: bots.into(),
        })
    }
}

impl OpeningCatalog {
    pub(crate) fn new(snapshot: &CatalogSnapshot, stream: Watch<CatalogEvent>) -> Result<Self> {
        match *stream.closed.borrow() {
            Some(CloseReason::Overloaded) => return Err(AppError::Overloaded),
            Some(_) => return Err(AppError::StorageUnavailable),
            None => {}
        }
        Ok(Self {
            snapshot: CatalogSnapshot {
                watch_id: stream.watch_id,
                ..snapshot.clone()
            },
            stream,
        })
    }

    pub fn snapshot(&self) -> &CatalogSnapshot {
        &self.snapshot
    }

    pub fn start_after_snapshot(self) -> Watch<CatalogEvent> {
        self.stream
    }
}

pub(crate) struct CatalogPublication {
    // Keep only routing information while the directory is observed.
    visible: HashSet<SessionId>,
    bots: HashSet<SessionId>,
    pending: Vec<CatalogEvent>,
    watches: HashMap<WatchId, Mailbox<CatalogEvent>>,
    valid: bool,
}

impl CatalogPublication {
    pub(crate) fn new() -> Self {
        Self {
            visible: HashSet::new(),
            bots: HashSet::new(),
            pending: Vec::new(),
            watches: HashMap::new(),
            valid: true,
        }
    }

    pub(crate) fn observed(&self) -> bool {
        !self.watches.is_empty()
    }

    pub(crate) fn subscribe(&mut self) -> Result<Watch<CatalogEvent>> {
        self.check_valid()?;
        register(&mut self.watches, MAILBOX_BATCHES)
    }

    pub(crate) fn seed(&mut self, snapshot: &CatalogSnapshot) {
        self.visible = snapshot.sessions.iter().map(|r| r.session.id).collect();
        self.bots = snapshot.bots.iter().map(|r| r.session.id).collect();
    }

    pub(crate) fn created(&mut self, session: &crate::Session) {
        if !self.watches.is_empty()
            && session
                .parent_id
                .is_none_or(|id| self.visible.contains(&id))
        {
            self.visible.insert(session.id);
        }
    }

    pub(crate) fn flush(&mut self, changes: &mut BTreeMap<SessionId, Arc<SessionSummary>>) {
        self.watches.retain(|_, m| !m.sender.is_closed());
        let pending = std::mem::take(&mut self.pending);
        if self.watches.is_empty() {
            self.visible = HashSet::new();
            self.bots = HashSet::new();
            return;
        }
        // A restore already includes the affected rows and refreshes their
        // member groups. Suppress only those summaries, never unrelated edits.
        if !changes.is_empty() {
            for event in &pending {
                if let CatalogEvent::SessionsUpdated { sessions, .. } = event {
                    for row in sessions {
                        changes.remove(&row.session.id);
                    }
                }
            }
            self.publish_summaries(changes);
        }
        self.publish(pending);
    }

    fn publish_summaries(&mut self, changes: &BTreeMap<SessionId, Arc<SessionSummary>>) {
        let (bots, mut sessions): (Vec<_>, Vec<_>) = changes
            .values()
            .filter(|r| self.visible.contains(&r.session.id) || self.bots.contains(&r.session.id))
            .cloned()
            .partition(|r| self.bots.contains(&r.session.id));
        sessions.sort_by_key(|r| r.session.parent_id.is_some());
        let mut events = Vec::new();
        if !sessions.is_empty() {
            events.push(CatalogEvent::SessionsUpdated {
                sessions,
                removed: vec![],
            });
        }
        if !bots.is_empty() {
            events.push(CatalogEvent::BotSessionsUpdated {
                sessions: bots,
                removed: vec![],
            });
        }
        self.publish(events);
    }

    pub(crate) fn visibility(
        &mut self,
        projects: Option<Vec<Project>>,
        sessions: Vec<Arc<SessionSummary>>,
        mut removed: Vec<SessionId>,
        archives: bool,
    ) {
        if self.watches.is_empty() {
            return;
        }
        let events = &mut self.pending;
        if let Some(projects) = projects {
            events.push(CatalogEvent::ProjectsUpdated(projects.into()));
        }
        removed.retain(|id| self.visible.remove(id));
        for row in &sessions {
            self.visible.insert(row.session.id);
        }
        if !sessions.is_empty() || !removed.is_empty() {
            events.push(CatalogEvent::SessionsUpdated { sessions, removed });
        }
        if archives {
            events.push(CatalogEvent::ArchivesInvalidated);
        }
    }

    pub(crate) fn bot_created(&mut self, row: Arc<SessionSummary>) {
        if !self.watches.is_empty() {
            self.bots.insert(row.session.id);
            self.publish(vec![CatalogEvent::BotSessionsUpdated {
                sessions: vec![row],
                removed: vec![],
            }]);
        }
    }
    pub(crate) fn bot_deleted(&mut self, id: SessionId) {
        if self.bots.remove(&id) {
            self.publish(vec![CatalogEvent::BotSessionsUpdated {
                sessions: vec![],
                removed: vec![id],
            }]);
        }
    }
    pub(crate) fn bots_updated(&mut self) {
        self.pending.push(CatalogEvent::BotsUpdated);
    }

    pub(crate) fn schedules_updated(&mut self, bot_id: SessionId) {
        self.publish(vec![CatalogEvent::SchedulesUpdated { bot_id }]);
    }

    pub(crate) fn check_valid(&self) -> Result<()> {
        if self.valid {
            Ok(())
        } else {
            Err(AppError::StorageUnavailable)
        }
    }

    fn publish(&mut self, events: Vec<CatalogEvent>) {
        if self.valid && !events.is_empty() {
            let size = events
                .iter()
                .map(|event| match event {
                    CatalogEvent::BotsUpdated
                    | CatalogEvent::SchedulesUpdated { .. }
                    | CatalogEvent::ArchivesInvalidated => RECORD_BYTES,
                    CatalogEvent::ProjectsUpdated(projects) => projects
                        .iter()
                        .map(|p| {
                            RECORD_BYTES
                                + p.directory.as_os_str().len()
                                + p.name.as_ref().map_or(0, String::len)
                        })
                        .sum(),
                    CatalogEvent::SessionsUpdated { sessions, removed }
                    | CatalogEvent::BotSessionsUpdated { sessions, removed } => {
                        sessions
                            .iter()
                            .map(|row| RECORD_BYTES + row.bytes())
                            .sum::<usize>()
                            + removed.len() * RECORD_BYTES
                    }
                })
                .sum::<usize>();
            let records = events
                .iter()
                .map(|event| match event {
                    CatalogEvent::BotsUpdated
                    | CatalogEvent::SchedulesUpdated { .. }
                    | CatalogEvent::ArchivesInvalidated => 1,
                    CatalogEvent::ProjectsUpdated(projects) => projects.len(),
                    CatalogEvent::SessionsUpdated { sessions, removed }
                    | CatalogEvent::BotSessionsUpdated { sessions, removed } => {
                        sessions.len() + removed.len()
                    }
                })
                .sum::<usize>();
            if size > MAX_PAYLOAD_BYTES || records > MAX_RECORDS {
                close_all(&mut self.watches, CloseReason::Overloaded);
            } else {
                let events: Arc<[CatalogEvent]> = events.into();
                self.watches
                    .retain(|&id, mailbox| mailbox.send(id, &events, 1));
            }
        }
    }

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
        close_all(&mut self.watches, CloseReason::StorageUnavailable);
    }
}

impl Drop for CatalogPublication {
    fn drop(&mut self) {
        self.invalidate();
    }
}
