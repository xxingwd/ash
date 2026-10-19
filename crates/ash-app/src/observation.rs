use crate::{Change, Scope, Snapshot};
use ash_core::{AppError, AshError, EntryBody, InputSource, ProjectId, SessionId};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::mpsc;

pub enum Observed {
    Snapshot {
        registration: u64,
        snapshot: Snapshot,
    },
    Change {
        registrations: Vec<u64>,
        change: Arc<Change>,
    },
}
pub struct Observer {
    pub(crate) id: u64,
    pub(crate) receiver: mpsc::UnboundedReceiver<Observed>,
}
impl Observer {
    pub async fn recv(&mut self) -> Option<Observed> {
        self.receiver.recv().await
    }
    pub fn id(&self) -> u64 {
        self.id
    }
}
pub(crate) struct Watcher {
    pub sender: mpsc::UnboundedSender<Observed>,
    pub scopes: BTreeMap<u64, (Scope, Option<SessionId>)>,
}
impl Watcher {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Observed>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            Self {
                sender,
                scopes: BTreeMap::new(),
            },
            receiver,
        )
    }
    pub fn send(&self, item: Observed) -> Result<(), AshError> {
        self.sender
            .send(item)
            .map_err(|_| AppError::StorageUnavailable.into())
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
            .filter_map(|(id, (scope, observed_root))| {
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
                        Some(*session_id) == session
                            || (related
                                && match change {
                                    Change::Session { .. }
                                    | Change::SessionDeleted { .. }
                                    | Change::Turn { .. } => true,
                                    Change::Entry { view } => matches!(
                                        view.entry.body,
                                        EntryBody::Input {
                                            source: InputSource::Agent { .. },
                                            ..
                                        }
                                    ),
                                    _ => false,
                                })
                    }
                };
                matches.then_some(*id)
            })
            .collect()
    }
}
