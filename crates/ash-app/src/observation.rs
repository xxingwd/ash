use crate::{Change, Scope, Snapshot};
use ash_core::ByteCount;
use ash_core::{AppError, AshError, ProjectId, SessionId};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore};

pub enum Observed {
    Snapshot {
        registration: u64,
        snapshot: Snapshot,
        budget: Option<Arc<OwnedSemaphorePermit>>,
    },
    Change {
        registrations: Vec<u64>,
        change: Arc<Change>,
        budget: Option<Arc<OwnedSemaphorePermit>>,
    },
    Page {
        registration: u64,
        request_id: String,
        page: crate::ReadPage,
        budget: Option<Arc<OwnedSemaphorePermit>>,
    },
    Closed {
        reason: AppError,
    },
}
pub struct Observer {
    pub(crate) id: u64,
    pub(crate) receiver: mpsc::Receiver<Observed>,
    pub(crate) closed: watch::Receiver<Option<AppError>>,
    pub(crate) closed_seen: bool,
}
impl Observer {
    pub async fn recv(&mut self) -> Option<Observed> {
        if self.closed_seen {
            return None;
        }
        if let Some(reason) = *self.closed.borrow() {
            self.closed_seen = true;
            self.receiver.close();
            while self.receiver.try_recv().is_ok() {}
            return Some(Observed::Closed { reason });
        }
        tokio::select! {
            biased;
            result=self.closed.changed()=> {
                if result.is_ok() { self.closed_seen=true;self.receiver.close();self.closed.borrow().map(|reason|Observed::Closed { reason }) } else { self.receiver.recv().await }
            }
            item=self.receiver.recv()=>item,
        }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
}
pub(crate) struct Watcher {
    pub sender: mpsc::Sender<Observed>,
    pub scopes: BTreeMap<u64, (Scope, Option<SessionId>, crate::HistoryLimit)>,
    pub ranges: BTreeMap<u64, BTreeMap<String, std::collections::HashSet<ash_core::MessageId>>>,
    pub active: std::collections::HashSet<ash_core::MessageId>,
    bytes: Arc<Semaphore>,
    closed: watch::Sender<Option<AppError>>,
}
impl Watcher {
    pub fn new() -> (
        Self,
        mpsc::Receiver<Observed>,
        watch::Receiver<Option<AppError>>,
    ) {
        let (sender, receiver) = mpsc::channel(128);
        let (closed, close_receiver) = watch::channel(None);
        (
            Self {
                sender,
                scopes: BTreeMap::new(),
                ranges: BTreeMap::new(),
                active: std::collections::HashSet::new(),
                bytes: Arc::new(Semaphore::new(64 * 1024 * 1024)),
                closed,
            },
            receiver,
            close_receiver,
        )
    }
    pub fn close(&self, reason: AppError) {
        self.closed.send_replace(Some(reason));
    }
    pub fn send(&self, mut item: Observed) -> Result<(), AshError> {
        let mut counter = ByteCount(0);
        let (budget, result) = match &mut item {
            Observed::Snapshot {
                snapshot, budget, ..
            } => (budget, serde_json::to_writer(&mut counter, snapshot)),
            Observed::Change { change, budget, .. } => {
                (budget, serde_json::to_writer(&mut counter, change))
            }
            Observed::Page { page, budget, .. } => {
                (budget, serde_json::to_writer(&mut counter, page))
            }
            Observed::Closed { .. } => return Err(AppError::Conflict.into()),
        };
        result.map_err(|error| AshError::Storage(error.to_string()))?;
        let permit = self
            .bytes
            .clone()
            .try_acquire_many_owned(counter.0.saturating_add(512).min(u32::MAX as usize) as u32);
        let Ok(permit) = permit else {
            self.closed.send_replace(Some(AppError::Overloaded));
            return Err(AppError::Overloaded.into());
        };
        *budget = Some(Arc::new(permit));
        self.sender.try_send(item).map_err(|_| {
            self.closed.send_replace(Some(AppError::Overloaded));
            AppError::Overloaded.into()
        })
    }
    pub fn matching(
        &self,
        change: &Change,
        project: Option<ProjectId>,
        session: Option<SessionId>,
        root: Option<SessionId>,
    ) -> Vec<u64> {
        self.scopes
            .iter()
            .filter_map(|(id, (scope, observed_root, _))| {
                let related = observed_root.is_some() && *observed_root == root;
                let matches = match scope {
                    Scope::Projects => {
                        matches!(change, Change::Project { .. } | Change::Preferences { .. })
                    }
                    Scope::Project { project_id } => {
                        Some(*project_id) == project
                            && matches!(
                                change,
                                Change::Session { .. } | Change::SessionDeleted { .. }
                            )
                    }
                    Scope::Session { session_id } => {
                        let covers = |message_id| {
                            self.ranges.get(id).is_some_and(|ranges| {
                                ranges.values().any(|ids| ids.contains(message_id))
                            })
                        };
                        let covered = match change {
                            Change::MessageUpdate { update } => covers(&update.message_id),
                            _ => false,
                        };
                        let in_scope = Some(*session_id) == session
                            || (related && covered)
                            || (related
                                && matches!(
                                    change,
                                    Change::Session { .. }
                                        | Change::SessionDeleted { .. }
                                        | Change::Communication { .. }
                                ));
                        in_scope
                            && match change {
                                Change::MessageUpdate { update } => {
                                    self.active.contains(&update.message_id) || covered
                                }
                                Change::MessageBaseline { message, .. } => {
                                    message.is_running()
                                        || matches!(
                                            message.delivery(),
                                            Some(ash_core::Delivery::Claimed { .. })
                                        )
                                        || self.active.contains(&message.id)
                                        || covers(&message.id)
                                }
                                _ => true,
                            }
                    }
                };
                matches.then_some(*id)
            })
            .collect()
    }
}
