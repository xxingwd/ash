//! Directory projection owned by the same writer as the selected branches.
use super::*;
use crate::Project;
use parking_lot::Mutex;

// Snapshots are delivered once, outside the bounded event mailbox.
const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;

pub(crate) type CatalogOwner = Arc<Mutex<CatalogPublication>>;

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
    pub sessions: Vec<Arc<SessionSummary>>,
    pub bots: Vec<Arc<SessionSummary>>,
}

pub struct OpeningCatalog {
    snapshot: CatalogSnapshot,
    pub(crate) stream: Watch<CatalogEvent>,
}

impl OpeningCatalog {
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
    pending: BTreeMap<SessionId, Arc<SessionSummary>>,
    detail_dirty: std::collections::BTreeSet<SessionId>,
    members_dirty: std::collections::BTreeSet<SessionId>,
    pub(crate) changes: HashMap<SessionId, Arc<SessionSummary>>,
    watches: HashMap<WatchId, Mailbox<CatalogEvent>>,
    valid: bool,
}

impl CatalogPublication {
    pub(crate) fn new() -> CatalogOwner {
        Arc::new(Mutex::new(Self {
            visible: HashSet::new(),
            bots: HashSet::new(),
            pending: BTreeMap::new(),
            detail_dirty: Default::default(),
            members_dirty: Default::default(),
            changes: HashMap::new(),
            watches: HashMap::new(),
            valid: true,
        }))
    }

    pub(crate) fn open(
        &mut self,
        projects: Vec<Project>,
        sessions: Vec<Arc<SessionSummary>>,
        bots: Vec<Arc<SessionSummary>>,
    ) -> Result<OpeningCatalog> {
        self.check_valid()?;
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
        let stream = self.subscribe(&sessions, &bots)?;
        Ok(OpeningCatalog {
            snapshot: CatalogSnapshot {
                watch_id: stream.watch_id,
                projects: projects.into(),
                sessions,
                bots,
            },
            stream,
        })
    }

    pub(crate) fn reopen(&mut self, snapshot: &CatalogSnapshot) -> Result<OpeningCatalog> {
        self.check_valid()?;
        let stream = self.subscribe(&snapshot.sessions, &snapshot.bots)?;
        Ok(OpeningCatalog {
            snapshot: CatalogSnapshot {
                watch_id: stream.watch_id,
                ..snapshot.clone()
            },
            stream,
        })
    }

    fn subscribe(
        &mut self,
        sessions: &[Arc<SessionSummary>],
        bots: &[Arc<SessionSummary>],
    ) -> Result<Watch<CatalogEvent>> {
        let stream = register(&mut self.watches)?;
        if self.watches.len() == 1 {
            self.visible = sessions.iter().map(|r| r.session.id).collect();
            self.bots = bots.iter().map(|r| r.session.id).collect();
        }
        Ok(stream)
    }

    pub(crate) fn mark_detail(&mut self, id: SessionId) {
        self.detail_dirty.insert(id);
    }

    pub(crate) fn mark_members(&mut self, root: SessionId) {
        self.members_dirty.insert(root);
    }

    pub(crate) fn take_detail_work(
        &mut self,
    ) -> (
        std::collections::BTreeSet<SessionId>,
        std::collections::BTreeSet<SessionId>,
    ) {
        (
            std::mem::take(&mut self.detail_dirty),
            std::mem::take(&mut self.members_dirty),
        )
    }

    pub(crate) fn created(&mut self, row: Arc<SessionSummary>) {
        if !self.watches.is_empty()
            && row
                .session
                .parent_id
                .is_none_or(|id| self.visible.contains(&id))
        {
            self.visible.insert(row.session.id);
            self.upsert(row);
        }
    }

    pub(crate) fn upsert(&mut self, row: Arc<SessionSummary>) {
        let id = row.session.id;
        self.changes.insert(id, row.clone());
        if self.visible.contains(&id) || self.bots.contains(&id) {
            self.pending.insert(id, row);
        }
    }

    pub(crate) fn flush(&mut self) {
        self.watches.retain(|_, m| !m.sender.is_closed());
        if self.watches.is_empty() {
            self.visible = HashSet::new();
            self.bots = HashSet::new();
            self.pending.clear();
            return;
        }
        if self.pending.is_empty() {
            return;
        }
        let (bots, mut sessions): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_values()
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
        let mut events = Vec::new();
        if let Some(projects) = projects {
            events.push(CatalogEvent::ProjectsUpdated(projects.into()));
        }
        removed.retain(|id| {
            self.pending.remove(id);
            self.visible.remove(id)
        });
        for row in &sessions {
            self.visible.insert(row.session.id);
            self.pending.remove(&row.session.id);
        }
        if !sessions.is_empty() || !removed.is_empty() {
            events.push(CatalogEvent::SessionsUpdated { sessions, removed });
        }
        if archives {
            events.push(CatalogEvent::ArchivesInvalidated);
        }
        self.publish(events);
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
        self.flush();
        self.publish(vec![CatalogEvent::BotsUpdated]);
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
                    .retain(|&id, mailbox| mailbox.send(id, &events));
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
