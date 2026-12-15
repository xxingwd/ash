//! Directory projection owned by the same writer as the selected branches.
use super::*;
use crate::Project;
use parking_lot::Mutex;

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

pub struct CatalogSnapshot {
    pub watch_id: WatchId,
    pub projects: Arc<[Project]>,
    pub sessions: Vec<Arc<SessionSummary>>,
    pub bots: Vec<Arc<SessionSummary>>,
}

pub struct OpeningCatalog {
    snapshot: CatalogSnapshot,
    stream: Watch<CatalogEvent>,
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
    projects: Arc<[Project]>,
    rows: BTreeMap<SessionId, Arc<SessionSummary>>,
    bots: BTreeMap<SessionId, Arc<SessionSummary>>,
    hidden: std::collections::BTreeSet<SessionId>,
    detail_dirty: std::collections::BTreeSet<SessionId>,
    members_dirty: std::collections::BTreeSet<SessionId>,
    watches: HashMap<WatchId, Mailbox<CatalogEvent>>,
    valid: bool,
}

impl CatalogPublication {
    pub(crate) fn seeded(
        projects: Vec<Project>,
        rows: BTreeMap<SessionId, Arc<SessionSummary>>,
    ) -> CatalogOwner {
        Arc::new(Mutex::new(Self {
            projects: projects.into(),
            rows,
            bots: BTreeMap::new(),
            hidden: Default::default(),
            detail_dirty: Default::default(),
            members_dirty: Default::default(),
            watches: HashMap::new(),
            valid: true,
        }))
    }

    pub(crate) fn open(&mut self) -> Result<OpeningCatalog> {
        if !self.valid {
            return Err(AppError::StorageUnavailable);
        }
        if self.rows.len() + self.bots.len() + self.projects.len() > MAX_RECORDS {
            return Err(AppError::PayloadTooLarge);
        }
        let bytes = self
            .rows
            .values()
            .chain(self.bots.values())
            .map(|row| RECORD_BYTES + row.bytes())
            .sum::<usize>()
            + self
                .projects
                .iter()
                .map(|p| {
                    RECORD_BYTES
                        + p.directory.as_os_str().len()
                        + p.name.as_ref().map_or(0, String::len)
                })
                .sum::<usize>();
        if bytes > MAX_PAYLOAD_BYTES {
            return Err(AppError::PayloadTooLarge);
        }
        let stream = register(&mut self.watches)?;
        Ok(OpeningCatalog {
            snapshot: CatalogSnapshot {
                watch_id: stream.watch_id,
                projects: self.projects.clone(),
                sessions: self.rows.values().cloned().collect(),
                bots: self.bots.values().cloned().collect(),
            },
            stream,
        })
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

    pub(crate) fn upsert(&mut self, row: Arc<SessionSummary>) {
        self.upsert_many([row]);
    }

    pub(crate) fn upsert_many(&mut self, rows: impl IntoIterator<Item = Arc<SessionSummary>>) {
        if !self.valid {
            return;
        }
        let mut sessions = Vec::new();
        let mut bots = Vec::new();
        for row in rows {
            let id = row.session.id;
            if let Some(prior) = self.bots.get_mut(&id) {
                if *prior != row {
                    *prior = row.clone();
                    bots.push(row);
                }
                continue;
            }
            if self.hidden.contains(&id)
                || row.session.parent_id.is_some_and(|parent| {
                    !self.rows.get(&parent).is_some_and(|root| {
                        root.session.parent_id.is_none()
                            && root.session.project_id == row.session.project_id
                    })
                })
                || self.rows.get(&id) == Some(&row)
            {
                continue;
            }
            self.rows.insert(id, row.clone());
            sessions.push(row);
        }
        let bytes: usize = sessions
            .iter()
            .chain(&bots)
            .map(|row| RECORD_BYTES + row.bytes())
            .sum();
        if sessions.len() + bots.len() > MAX_RECORDS || bytes > MAX_PAYLOAD_BYTES {
            close_all(&mut self.watches, CloseReason::Overloaded);
            return;
        }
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
        if !events.is_empty() {
            let events: Arc<[CatalogEvent]> = events.into();
            self.watches
                .retain(|&id, mailbox| mailbox.send(id, &events));
        }
    }

    fn notify_change(&mut self, event: CatalogEvent) {
        if self.valid {
            let events = Arc::from([event]);
            self.watches
                .retain(|&id, mailbox| mailbox.send(id, &events));
        }
    }

    pub(crate) fn bots_updated(&mut self) {
        self.notify_change(CatalogEvent::BotsUpdated);
    }

    pub(crate) fn schedules_updated(&mut self, bot_id: SessionId) {
        self.notify_change(CatalogEvent::SchedulesUpdated { bot_id });
    }

    pub(crate) fn check_valid(&self) -> Result<()> {
        if self.valid {
            Ok(())
        } else {
            Err(AppError::StorageUnavailable)
        }
    }

    pub(crate) fn prior_rows(&self) -> BTreeMap<SessionId, Arc<SessionSummary>> {
        self.rows
            .iter()
            .chain(&self.bots)
            .map(|(&id, row)| (id, row.clone()))
            .collect()
    }

    pub(crate) fn reconcile(&mut self, cut: crate::storage::catalog::CatalogCut) {
        if !self.valid {
            return;
        }
        let delta = cut.delta(&self.projects, &self.rows);
        let mut events = Vec::new();
        if delta.projects_changed {
            events.push(CatalogEvent::ProjectsUpdated(cut.projects.clone().into()));
        }
        if !delta.sessions.is_empty() || !delta.removed.is_empty() {
            events.push(CatalogEvent::SessionsUpdated {
                sessions: delta.sessions,
                removed: delta.removed,
            });
        }
        if cut.archives_invalidated {
            events.push(CatalogEvent::ArchivesInvalidated);
        }
        let mut bots = cut.bots;
        let removed = self
            .bots
            .keys()
            .filter(|id| !bots.contains_key(id))
            .copied()
            .collect::<Vec<_>>();
        // Existing live rows are owned by the session publication, not a SQL rebuild.
        let mut added = Vec::new();
        for (id, row) in &mut bots {
            if let Some(prior) = self.bots.get(id) {
                *row = prior.clone();
            } else {
                added.push(row.clone());
            }
        }
        if !added.is_empty() || !removed.is_empty() {
            events.push(CatalogEvent::BotSessionsUpdated {
                sessions: added,
                removed,
            });
        }
        self.bots = bots;
        self.projects = cut.projects.into();
        self.rows = cut.rows;
        self.hidden = cut.hidden;
        if !events.is_empty() {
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
