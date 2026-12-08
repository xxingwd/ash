use crate::{Change, Scope};
use ash_core::ByteCount;
use ash_core::{AppError, AshError, ProjectId, SessionId};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore};

pub enum Observed {
    Change {
        scopes: Vec<Scope>,
        change: Arc<Change>,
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
        loop {
            if let Some(reason) = *self.closed.borrow() {
                self.closed_seen = true;
                self.receiver.close();
                while self.receiver.try_recv().is_ok() {}
                return Some(Observed::Closed { reason });
            }
            tokio::select! {
                biased;
                result = self.closed.changed() => {
                    if result.is_err() {
                        return self.receiver.recv().await;
                    }
                    // Re-enter the same terminal path so queued payloads and their
                    // permits are released before Closed, even after a pending recv.
                }
                item = self.receiver.recv() => return item,
            }
        }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
}
/// The sole observer registry, shared by direct App operations and Runtime publication.
#[derive(Default)]
pub(crate) struct Registry {
    pub(crate) watchers: std::collections::HashMap<u64, Watcher>,
    next_id: u64,
    closed: bool,
}
impl Registry {
    pub(crate) fn create(&mut self) -> Result<Observer, AshError> {
        if self.closed {
            return Err(AppError::StorageUnavailable.into());
        }
        self.next_id = self.next_id.checked_add(1).ok_or(AppError::Overloaded)?;
        let id = self.next_id;
        let (watcher, receiver, closed) = Watcher::new();
        self.watchers.insert(id, watcher);
        Ok(Observer {
            id,
            receiver,
            closed,
            closed_seen: false,
        })
    }
    pub(crate) fn subscribe(
        &mut self,
        id: u64,
        scope: Scope,
        root: Option<SessionId>,
    ) -> Result<(), AshError> {
        if self.closed {
            return Err(AppError::StorageUnavailable.into());
        }
        let watcher = self.watchers.get_mut(&id).ok_or(AppError::NotFound)?;
        if watcher.scopes.contains_key(&scope) {
            return Err(AppError::Conflict.into());
        }
        watcher.scopes.insert(scope, root);
        Ok(())
    }
    pub(crate) fn unsubscribe(&mut self, id: u64, scope: &Scope) {
        if let Some(watcher) = self.watchers.get_mut(&id) {
            watcher.scopes.remove(scope);
        }
    }
    pub(crate) fn release(&mut self, id: u64) {
        self.watchers.remove(&id);
    }
    pub(crate) fn publish(&mut self, change: Change, session: Option<&crate::Session>) {
        let change = Arc::new(change);
        let mut charge = None;
        self.watchers.retain(|_, watcher| {
            if watcher.sender.is_closed() {
                return false;
            }
            let scopes = watcher.matching(
                &change,
                session.map(|s| s.project_id),
                session.map(|s| s.id),
                session.map(|s| s.root_id),
            );
            if scopes.is_empty() {
                return true;
            }
            charge
                .get_or_insert_with(|| payload_charge(change.as_ref()))
                .as_ref()
                .is_ok_and(|&charge| {
                    watcher
                        .send_charged(
                            Observed::Change {
                                scopes,
                                change: change.clone(),
                                budget: None,
                            },
                            charge,
                        )
                        .is_ok()
                })
        });
    }
    /// Publish every deletion before revoking exact scopes, preserving delivery to related scopes.
    pub(crate) fn deleted(&mut self, sessions: &[crate::Session]) {
        for session in sessions {
            self.publish(
                Change::SessionDeleted {
                    session_id: session.id,
                },
                Some(session),
            );
        }
        for watcher in self.watchers.values_mut() {
            for session in sessions {
                watcher.scopes.remove(&Scope::Session {
                    session_id: session.id,
                });
            }
        }
    }
    pub(crate) fn stop_admission(&mut self) {
        self.closed = true;
    }
    pub(crate) fn shutdown(&mut self) {
        self.stop_admission();
        self.watchers.clear();
    }
}

pub(crate) struct Watcher {
    pub sender: mpsc::Sender<Observed>,
    pub scopes: BTreeMap<Scope, Option<SessionId>>,
    bytes: Arc<Semaphore>,
    closed: watch::Sender<Option<AppError>>,
}

pub(crate) fn payload_charge(payload: &impl serde::Serialize) -> Result<u32, AshError> {
    let mut counter = ByteCount(0);
    serde_json::to_writer(&mut counter, payload)
        .map_err(|error| AshError::Storage(error.into()))?;
    Ok(counter.0.saturating_add(512).min(u32::MAX as usize) as u32)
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
    pub fn send(&self, item: Observed) -> Result<(), AshError> {
        let charge = match &item {
            Observed::Change { change, .. } => payload_charge(change),
            Observed::Closed { .. } => return Err(AppError::Conflict.into()),
        }?;
        self.send_charged(item, charge)
    }

    pub fn send_charged(&self, mut item: Observed, charge: u32) -> Result<(), AshError> {
        let budget = match &mut item {
            Observed::Change { budget, .. } => budget,
            Observed::Closed { .. } => return Err(AppError::Conflict.into()),
        };
        let Ok(permit) = self.bytes.clone().try_acquire_many_owned(charge) else {
            self.close(AppError::Overloaded);
            return Err(AppError::Overloaded.into());
        };
        *budget = Some(Arc::new(permit));
        self.sender.try_send(item).map_err(|_| {
            self.close(AppError::Overloaded);
            AppError::Overloaded.into()
        })
    }
    pub fn observes_session(&self, session: &crate::Session) -> bool {
        !self.sender.is_closed()
            && self.scopes.iter().any(|(scope, root)| {
                Self::session_in_scope(
                    scope,
                    *root,
                    Some(session.project_id),
                    Some(session.id),
                    Some(session.root_id),
                )
            })
    }

    pub fn observes_session_events(&self, session: &crate::Session) -> bool {
        !self.sender.is_closed()
            && self.scopes.iter().any(|(scope, root)| {
                matches!(scope, Scope::Session { .. })
                    && Self::session_in_scope(
                        scope,
                        *root,
                        Some(session.project_id),
                        Some(session.id),
                        Some(session.root_id),
                    )
            })
    }

    fn session_in_scope(
        scope: &Scope,
        observed_root: Option<SessionId>,
        project: Option<ProjectId>,
        session: Option<SessionId>,
        root: Option<SessionId>,
    ) -> bool {
        match scope {
            Scope::Projects => false,
            Scope::Project { project_id } => Some(*project_id) == project && session == root,
            Scope::Session { session_id } => {
                Some(*session_id) == session || (observed_root.is_some() && observed_root == root)
            }
        }
    }

    pub fn matching(
        &self,
        change: &Change,
        project: Option<ProjectId>,
        session: Option<SessionId>,
        root: Option<SessionId>,
    ) -> Vec<Scope> {
        self.scopes
            .iter()
            .filter_map(|(scope, observed_root)| {
                let matches = match scope {
                    Scope::Projects => matches!(
                        change,
                        Change::ProjectChanged { .. }
                            | Change::ProjectsChanged
                            | Change::ArchivesChanged
                    ),
                    Scope::Project { project_id } => match change {
                        Change::SessionsChanged {
                            project_id: changed,
                        } => project_id == changed,
                        Change::SessionChanged { .. } | Change::SessionDeleted { .. } => {
                            Self::session_in_scope(scope, *observed_root, project, session, root)
                        }
                        _ => false,
                    },
                    Scope::Session { session_id } => {
                        if let Change::SessionsChanged { project_id } = change {
                            Some(*project_id) == project
                        } else {
                            let exact = Some(*session_id) == session;
                            let related = observed_root.is_some() && *observed_root == root;
                            if matches!(
                                change,
                                Change::HistoryChanged { .. } | Change::BranchesChanged { .. }
                            ) {
                                exact
                            } else if matches!(
                                change,
                                Change::SessionChanged { .. } | Change::SessionDeleted { .. }
                            ) {
                                exact || related
                            } else {
                                exact
                                    || (related
                                        && matches!(
                                            change,
                                            Change::TurnChanged { .. }
                                                | Change::TimelineChanged { .. }
                                                | Change::ItemsChanged { .. }
                                                | Change::ItemsRemoved { .. }
                                        ))
                            }
                        }
                    }
                };
                matches.then(|| scope.clone())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ItemId, TurnId};
    fn change() -> Arc<Change> {
        Arc::new(Change::ProjectChanged {
            project_id: ProjectId::new(),
        })
    }
    fn enqueue(watcher: &Watcher, change: &Arc<Change>) {
        watcher
            .send(Observed::Change {
                scopes: vec![Scope::Projects],
                change: change.clone(),
                budget: None,
            })
            .unwrap();
    }
    fn observer(
        receiver: mpsc::Receiver<Observed>,
        closed: watch::Receiver<Option<AppError>>,
    ) -> Observer {
        Observer {
            id: 1,
            receiver,
            closed,
            closed_seen: false,
        }
    }

    #[tokio::test]
    async fn registry_shutdown_refuses_new_observers_and_drains_queued_changes() {
        let mut registry = Registry::default();
        let mut observer = registry.create().unwrap();
        registry
            .subscribe(observer.id(), Scope::Projects, None)
            .unwrap();
        enqueue(registry.watchers.get(&observer.id()).unwrap(), &change());
        registry.stop_admission();
        assert!(matches!(
            registry.create(),
            Err(AshError::App(AppError::StorageUnavailable))
        ));
        assert!(matches!(
            registry.subscribe(observer.id(), Scope::Projects, None),
            Err(AshError::App(AppError::StorageUnavailable))
        ));
        registry.shutdown();
        assert!(matches!(
            observer.recv().await,
            Some(Observed::Change { .. })
        ));
        assert!(observer.recv().await.is_none());
    }

    #[tokio::test]
    async fn shared_charge_does_not_share_permits_or_overload_between_watchers() {
        let (mut slow, slow_rx, slow_closed) = Watcher::new();
        let (fast, fast_rx, fast_closed) = Watcher::new();
        let change = change();
        let charge = payload_charge(&change).unwrap();
        slow.bytes = Arc::new(Semaphore::new(charge as usize));
        let mut slow_observer = observer(slow_rx, slow_closed);
        let mut fast_observer = observer(fast_rx, fast_closed);
        let send = |watcher: &Watcher| {
            watcher.send_charged(
                Observed::Change {
                    scopes: vec![Scope::Projects],
                    change: change.clone(),
                    budget: None,
                },
                charge,
            )
        };
        let available = fast.bytes.available_permits();
        send(&slow).unwrap();
        send(&fast).unwrap();
        assert!(matches!(
            send(&slow),
            Err(AshError::App(AppError::Overloaded))
        ));
        assert!(matches!(
            slow_observer.recv().await,
            Some(Observed::Closed {
                reason: AppError::Overloaded
            })
        ));
        assert_eq!(fast.bytes.available_permits(), available - charge as usize);
        assert!(matches!(
            fast_observer.recv().await,
            Some(Observed::Change { .. })
        ));
        assert_eq!(fast.bytes.available_permits(), available);
    }

    #[tokio::test]
    async fn closing_a_pending_receive_discards_queued_events_and_releases_their_budget() {
        let (watcher, receiver, closed) = Watcher::new();
        let mut observer = observer(receiver, closed);
        let change = change();
        let available = watcher.bytes.available_permits();
        {
            let receive = observer.recv();
            tokio::pin!(receive);
            assert!(futures::poll!(&mut receive).is_pending());
            enqueue(&watcher, &change);
            enqueue(&watcher, &change);
            assert!(watcher.bytes.available_permits() < available);
            assert_eq!(Arc::strong_count(&change), 3);
            watcher.close(AppError::Overloaded);
            assert!(matches!(
                receive.await,
                Some(Observed::Closed {
                    reason: AppError::Overloaded
                })
            ));
        }
        assert_eq!(
            watcher.bytes.available_permits(),
            available,
            "Closed must release queued payload permits before the Observer is dropped"
        );
        assert_eq!(Arc::strong_count(&change), 1);
        assert!(observer.receiver.is_empty());
        assert!(
            observer.recv().await.is_none(),
            "Closed is delivered only once"
        );
    }

    #[tokio::test]
    async fn closing_before_receive_discards_only_queued_events_not_a_callers_delivered_event() {
        let (watcher, receiver, closed) = Watcher::new();
        let mut observer = observer(receiver, closed);
        let available = watcher.bytes.available_permits();
        let change = change();
        enqueue(&watcher, &change);
        let delivered = observer.recv().await.unwrap();
        let held = watcher.bytes.available_permits();
        assert!(held < available);
        enqueue(&watcher, &change);
        watcher.close(AppError::StorageUnavailable);
        assert!(matches!(
            observer.recv().await,
            Some(Observed::Closed {
                reason: AppError::StorageUnavailable
            })
        ));
        assert_eq!(
            watcher.bytes.available_permits(),
            held,
            "a consumer still owns its previously delivered payload"
        );
        assert_eq!(Arc::strong_count(&change), 2);
        drop(delivered);
        assert_eq!(watcher.bytes.available_permits(), available);
        assert_eq!(Arc::strong_count(&change), 1);
        assert!(observer.recv().await.is_none());
    }

    #[tokio::test]
    async fn cancelling_receive_preserves_the_event_and_budget_until_the_next_receive() {
        let (watcher, receiver, closed) = Watcher::new();
        let mut observer = observer(receiver, closed);
        let change = change();
        let available = watcher.bytes.available_permits();
        {
            let receive = observer.recv();
            tokio::pin!(receive);
            assert!(futures::poll!(&mut receive).is_pending());
            enqueue(&watcher, &change);
            // Drop the pending future without polling it again, as a cancelled select does.
        }
        assert!(watcher.bytes.available_permits() < available);
        assert_eq!(Arc::strong_count(&change), 2);
        let delivered = observer.recv().await.unwrap();
        assert!(
            matches!(&delivered, Observed::Change { change: actual, .. } if Arc::ptr_eq(actual, &change))
        );
        drop(delivered);
        assert_eq!(watcher.bytes.available_permits(), available);
        assert_eq!(Arc::strong_count(&change), 1);
    }

    #[tokio::test]
    async fn a_dropped_watcher_delivers_its_buffered_events_before_ending_the_stream() {
        let (watcher, receiver, closed) = Watcher::new();
        let mut observer = observer(receiver, closed);
        let change = change();
        enqueue(&watcher, &change);
        drop(watcher);
        assert!(matches!(
            observer.recv().await,
            Some(Observed::Change { .. })
        ));
        assert!(observer.recv().await.is_none());
        assert_eq!(Arc::strong_count(&change), 1);
    }

    #[test]
    fn related_session_changes_route_by_scope() {
        let (mut watcher, _, _) = Watcher::new();
        let project_id = ProjectId::new();
        let root = SessionId::new();
        let child = SessionId::new();
        let root_scope = Scope::Session { session_id: root };
        let child_scope = Scope::Session { session_id: child };
        let project_scope = Scope::Project { project_id };
        watcher.scopes.insert(root_scope.clone(), Some(root));
        watcher.scopes.insert(project_scope.clone(), None);
        watcher.scopes.insert(Scope::Projects, None);
        let deleted = Change::SessionDeleted { session_id: child };
        let matches = watcher.matching(&deleted, Some(project_id), Some(child), Some(root));
        assert!(matches.contains(&root_scope));
        assert_eq!(matches.len(), 1);
        let history = Change::HistoryChanged { session_id: child };
        assert!(watcher
            .matching(&history, Some(project_id), Some(child), Some(root))
            .is_empty());
        watcher.scopes.insert(child_scope.clone(), Some(root));
        assert_eq!(
            watcher.matching(&history, Some(project_id), Some(child), Some(root)),
            std::slice::from_ref(&child_scope)
        );
        let turn = Change::TurnChanged {
            session_id: child,
            turn_id: TurnId::new(),
        };
        let matches = watcher.matching(&turn, Some(project_id), Some(child), Some(root));
        assert!(matches.contains(&root_scope));
        assert!(matches.contains(&child_scope));
        assert_eq!(matches.len(), 2);
        let item = Change::ItemsChanged {
            session_id: child,
            turn_id: TurnId::new(),
            item_ids: vec![ItemId::new()],
        };
        watcher.scopes.remove(&child_scope);
        assert_eq!(
            watcher.matching(&item, Some(project_id), Some(child), Some(root)),
            [root_scope]
        );
    }
}
