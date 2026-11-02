use crate::{Change, Scope, Snapshot};
use ash_core::ByteCount;
use ash_core::{AppError, AshError, ProjectId, SessionId};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};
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
    pub ranges: BTreeMap<u64, BTreeMap<String, ReadRange>>,
    pub active: std::collections::HashSet<ash_core::MessageId>,
    parts: HashMap<ash_core::MessageId, HashMap<ash_core::PartId, u64>>,
    outside: HashMap<ash_core::MessageId, HashSet<ash_core::PartId>>,
    bytes: Arc<Semaphore>,
    closed: watch::Sender<Option<AppError>>,
}

pub(crate) enum ReadRange {
    Messages(std::collections::HashSet<ash_core::MessageId>),
    Process(crate::ProcessRange),
}
impl ReadRange {
    pub fn contains(&self, id: &ash_core::MessageId) -> bool {
        match self {
            Self::Messages(ids) => ids.contains(id),
            Self::Process(range) => range.message_id == *id,
        }
    }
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
                parts: HashMap::new(),
                outside: HashMap::new(),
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
    pub fn remember_message(&mut self, message: &crate::MessageView) {
        self.outside.insert(
            message.id,
            message.overview.outside.iter().copied().collect(),
        );
        self.remember_parts(message.id, &message.parts);
    }
    pub fn remember_parts(&mut self, message: ash_core::MessageId, parts: &[crate::PartView]) {
        self.parts
            .entry(message)
            .or_default()
            .extend(parts.iter().map(|part| (part.id, part.position)));
    }
    fn wants_process(&self, message: ash_core::MessageId, position: u64) -> bool {
        self.ranges
            .values()
            .flat_map(|ranges| ranges.values())
            .any(|range| {
                matches!(range, ReadRange::Process(range) if range.message_id == message
                && position >= range.start && (range.after.is_none() || position < range.end))
            })
    }
    pub fn project_update(
        &mut self,
        update: &crate::MessageUpdate,
        mut read_part: impl FnMut(ash_core::PartId) -> Option<crate::PartView>,
    ) -> crate::MessageUpdate {
        use crate::PartOperation;
        let message = update.message_id;
        let previous = self.outside.get(&message).cloned().unwrap_or_default();
        let outside = update
            .overview
            .as_ref()
            .map(|overview| overview.outside.iter().copied().collect())
            .unwrap_or_else(|| previous.clone());
        let mut baselines: Vec<_> = outside
            .difference(&previous)
            .filter_map(|id| {
                update
                    .parts
                    .iter()
                    .find(|part| part.id == *id)
                    .cloned()
                    .or_else(|| read_part(*id))
            })
            .collect();
        baselines.sort_unstable_by_key(|part| part.position);
        let baseline_ids: HashSet<_> = baselines.iter().map(|part| part.id).collect();
        let mut operations = Vec::new();
        for operation in &update.operations {
            match operation {
                PartOperation::Confirm { part_ids } | PartOperation::Remove { part_ids } => {
                    let ids: Vec<_> = part_ids
                        .iter()
                        .copied()
                        .filter(|id| {
                            !baseline_ids.contains(id)
                                && self
                                    .parts
                                    .get(&message)
                                    .is_some_and(|parts| parts.contains_key(id))
                        })
                        .collect();
                    if ids.is_empty() {
                        continue;
                    }
                    if matches!(operation, PartOperation::Remove { .. }) {
                        if let Some(parts) = self.parts.get_mut(&message) {
                            parts.retain(|id, _| !ids.contains(id));
                        }
                        operations.push(PartOperation::Remove { part_ids: ids });
                    } else {
                        operations.push(PartOperation::Confirm { part_ids: ids });
                    }
                }
                _ => {
                    let Some((id, position)) = operation.single_part() else {
                        continue;
                    };
                    let position = position.or_else(|| {
                        self.parts
                            .get(&message)
                            .and_then(|parts| parts.get(&id))
                            .copied()
                    });
                    if baseline_ids.contains(&id) {
                        continue;
                    }
                    if outside.contains(&id)
                        || position.is_some_and(|position| self.wants_process(message, position))
                    {
                        if let Some(position) = position {
                            self.parts.entry(message).or_default().insert(id, position);
                        }
                        operations.push(operation.clone());
                    }
                }
            }
        }
        self.remember_parts(message, &baselines);
        self.outside.insert(message, outside);
        crate::MessageUpdate {
            session_id: update.session_id,
            message_id: message,
            state: update.state.clone(),
            overview: update.overview.clone(),
            parts: baselines,
            operations,
        }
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
