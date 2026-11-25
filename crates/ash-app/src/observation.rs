use crate::{Change, Scope, Snapshot};
use ash_core::ByteCount;
use ash_core::{AppError, AshError, ProjectId, SessionId};
use std::{
    collections::{BTreeMap, HashSet},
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
pub(crate) struct Watcher {
    pub sender: mpsc::Sender<Observed>,
    pub scopes: BTreeMap<u64, (Scope, Option<SessionId>, crate::HistoryLimit)>,
    pub ranges: BTreeMap<u64, BTreeMap<String, ReadRange>>,
    pub active: HashSet<ash_core::TurnId>,
    bytes: Arc<Semaphore>,
    closed: watch::Sender<Option<AppError>>,
}

pub(crate) enum ReadRange {
    Turns(HashSet<ash_core::TurnId>),
    Items(crate::ItemRange),
    GroupItems(crate::ItemRange),
    Timeline {
        turn_id: ash_core::TurnId,
        direct: HashSet<ash_core::ItemId>,
    },
    Detail {
        turn_id: ash_core::TurnId,
        item_id: ash_core::ItemId,
    },
}
impl ReadRange {
    pub fn contains(&self, id: &ash_core::TurnId) -> bool {
        match self {
            Self::Turns(ids) => ids.contains(id),
            Self::Items(range) | Self::GroupItems(range) => range.turn_id == *id,
            Self::Timeline { turn_id, .. } => turn_id == id,
            Self::Detail { turn_id, .. } => turn_id == id,
        }
    }
    fn covers_overview(
        &self,
        item: &crate::ItemOverview,
        active: bool,
        assistant_text: bool,
    ) -> bool {
        let covers_position = |range: &crate::ItemRange| {
            range.turn_id == item.turn_id
                && item.position >= range.start
                && item.position < range.end
        };
        match self {
            Self::Items(range) => {
                covers_position(range)
                    || (active
                        && range.after.is_none()
                        && range.turn_id == item.turn_id
                        && item.position >= range.start)
            }
            Self::GroupItems(range) => covers_position(range),
            Self::Detail { turn_id, item_id } => *turn_id == item.turn_id && *item_id == item.id,
            Self::Timeline { turn_id, direct } => {
                *turn_id == item.turn_id && direct.contains(&item.id)
            }
            Self::Turns(turns) => assistant_text && turns.contains(&item.turn_id),
        }
    }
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
                ranges: BTreeMap::new(),
                active: HashSet::new(),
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
    pub fn wants_detail(&self, item_id: ash_core::ItemId) -> bool {
        self.ranges
            .values()
            .flat_map(|ranges| ranges.values())
            .any(|range| matches!(range, ReadRange::Detail { item_id: id, .. } if *id == item_id))
    }
    pub fn install_snapshot(
        &mut self,
        registration: u64,
        snapshot: Snapshot,
    ) -> Result<(), AshError> {
        let mut ranges = BTreeMap::new();
        if let Some(range) = &snapshot.history {
            ranges.insert(
                range.range_id.clone(),
                ReadRange::Turns(range.turn_ids.iter().copied().collect()),
            );
        }
        if let Some(range_id) = &snapshot.queue_range_id {
            let ids = snapshot
                .turns
                .iter()
                .filter(|turn| matches!(turn.state, ash_core::TurnState::Pending { .. }))
                .map(|turn| turn.id)
                .collect();
            ranges.insert(range_id.clone(), ReadRange::Turns(ids));
        }
        self.ranges.insert(registration, ranges);
        self.active.extend(
            snapshot
                .turns
                .iter()
                .filter(|turn| turn.is_running())
                .map(|turn| turn.id),
        );
        self.send(Observed::Snapshot {
            registration,
            snapshot,
            budget: None,
        })
    }
    pub fn send(&self, item: Observed) -> Result<(), AshError> {
        let charge = match &item {
            Observed::Snapshot { snapshot, .. } => payload_charge(snapshot),
            Observed::Change { change, .. } => payload_charge(change),
            Observed::Page { page, .. } => payload_charge(page),
            Observed::Closed { .. } => return Err(AppError::Conflict.into()),
        }?;
        self.send_charged(item, charge)
    }

    pub fn send_charged(&self, mut item: Observed, charge: u32) -> Result<(), AshError> {
        let budget = match &mut item {
            Observed::Snapshot { budget, .. }
            | Observed::Change { budget, .. }
            | Observed::Page { budget, .. } => budget,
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
            && self.scopes.values().any(|(scope, root, _)| {
                Self::session_in_scope(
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
            Scope::Project { project_id } => Some(*project_id) == project,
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
    ) -> Vec<u64> {
        let (turn, item) = match change {
            Change::TurnUpdate { update } => (Some(update.turn_id), None),
            Change::TurnBaseline { turn, .. } => (Some(turn.id), None),
            Change::ItemBaseline { item, .. } => (Some(item.turn_id), Some(item)),
            Change::TimelineChanged { turn_id, .. } => (Some(*turn_id), None),
            Change::ItemUpdate { update } => (Some(update.turn_id), Some(&update.item)),
            Change::ItemsRemoved { turn_id, .. } => (Some(*turn_id), None),
            Change::ItemDetailUpdate { turn_id, .. } => (Some(*turn_id), None),
            _ => (None, None),
        };
        let needs_lease = item.is_some()
            || matches!(
                change,
                Change::TimelineChanged { .. } | Change::ItemDetailUpdate { .. }
            );
        let assistant_text = item.is_some_and(|item| matches!(&item.body,
            crate::ItemPreview::Message { source: crate::MessageSourcePreview::Assistant, content, .. }
                if content.iter().any(|part| matches!(part, crate::MessageContentView::Text { .. }))));
        self.scopes.iter().filter_map(|(id, (scope, observed_root, _))| {
            let session_fact = matches!(change, Change::Session { .. } | Change::SessionDeleted { .. });
            let matches = match scope {
                Scope::Projects => matches!(change, Change::Project { .. }),
                _ if session_fact => Self::session_in_scope(scope, *observed_root, project, session, root),
                Scope::Project { .. } => false,
                Scope::Session { session_id } => {
                    let exact_session = Some(*session_id) == session;
                    let related = observed_root.is_some() && *observed_root == root;
                    if !exact_session && !related { return None; }
                    match turn {
                        None => exact_session,
                        Some(turn_id) => {
                            let active = self.active.contains(&turn_id);
                            if exact_session && active && !needs_lease { return Some(*id); }
                            self.ranges.get(id).is_some_and(|ranges| ranges.values().any(|range| {
                                if let Some(item) = item {
                                    range.covers_overview(item, active, assistant_text)
                                } else {
                                    match change {
                                        Change::TimelineChanged { .. } => matches!(range, ReadRange::Timeline { turn_id: owner, .. } if *owner == turn_id),
                                        Change::ItemDetailUpdate { item_id, .. } => matches!(range, ReadRange::Detail { turn_id: owner, item_id: loaded } if *owner == turn_id && loaded == item_id),
                                        _ => range.contains(&turn_id),
                                    }
                                }
                            }))
                        }
                    }
                }
            };
            matches.then_some(*id)
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{ItemId, TurnId};
    fn process(watcher: &mut Watcher, turn: TurnId, name: &str) {
        let scope = watcher.scopes.entry(1).or_insert_with(|| {
            let session_id = SessionId::new();
            (
                Scope::Session { session_id },
                Some(session_id),
                crate::HistoryLimit::default(),
            )
        });
        let Scope::Session { session_id } = scope.0 else {
            panic!("session scope");
        };
        watcher.ranges.entry(1).or_default().insert(
            name.into(),
            ReadRange::Items(crate::ItemRange {
                range_id: name.into(),
                session_id,
                turn_id: turn,
                start: 0,
                end: 2,
                before: None,
                after: Some(crate::ItemCursor {
                    turn_id: turn,
                    item_id: ItemId::new(),
                    position: 2,
                }),
            }),
        );
    }
    fn receives_item(watcher: &Watcher, turn: TurnId, item: ItemId, position: u64) -> bool {
        let (scope, root, _) = &watcher.scopes[&1];
        let Scope::Session { session_id } = *scope else {
            panic!("session scope");
        };
        let change = Change::ItemUpdate {
            update: crate::ItemUpdate {
                session_id,
                turn_id: turn,
                item: crate::ItemOverview {
                    id: item,
                    turn_id: turn,
                    position,
                    durability: crate::ItemDurability::Temporary,
                    body: crate::ItemPreview::Reasoning {
                        text: "test".into(),
                        elapsed_seconds: 0,
                        finished: false,
                    },
                },
            },
        };
        watcher.matching(&change, None, Some(session_id), *root) == [1]
    }

    fn change() -> Arc<Change> {
        Arc::new(Change::Project {
            project: crate::Project {
                id: ProjectId::new(),
                directory: std::path::PathBuf::from("fixture"),
                name: Some("fixture".into()),
                archived: false,
            },
        })
    }
    fn enqueue(watcher: &Watcher, change: &Arc<Change>) {
        watcher
            .send(Observed::Change {
                registrations: vec![1],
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
                    registrations: vec![1],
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
    fn related_sessions_need_the_exact_timeline_lease_but_receive_session_facts() {
        let (mut watcher, _, _) = Watcher::new();
        let project_id = ProjectId::new();
        let root = SessionId::new();
        let child = SessionId::new();
        let turn_id = TurnId::new();
        let limit = crate::HistoryLimit::default();
        watcher
            .scopes
            .insert(1, (Scope::Session { session_id: root }, Some(root), limit));
        watcher
            .scopes
            .insert(2, (Scope::Project { project_id }, None, limit));
        watcher.scopes.insert(3, (Scope::Projects, None, limit));
        watcher.active.insert(turn_id);
        process(&mut watcher, turn_id, "items");
        let deleted = Change::SessionDeleted { session_id: child };
        assert_eq!(
            watcher.matching(&deleted, Some(project_id), Some(child), Some(root)),
            [1, 2]
        );
        let timeline = Change::TimelineChanged {
            session_id: child,
            turn_id,
        };
        assert!(watcher
            .matching(&timeline, Some(project_id), Some(child), Some(root))
            .is_empty());
        watcher.ranges.entry(1).or_default().insert(
            "timeline".into(),
            ReadRange::Timeline {
                turn_id,
                direct: HashSet::new(),
            },
        );
        assert_eq!(
            watcher.matching(&timeline, Some(project_id), Some(child), Some(root)),
            [1]
        );
        assert!(watcher
            .matching(
                &timeline,
                Some(project_id),
                Some(child),
                Some(SessionId::new())
            )
            .is_empty());
    }

    #[test]
    fn item_ranges_only_cover_the_requested_positions_and_owner() {
        let (mut watcher, _, _) = Watcher::new();
        let turn = TurnId::new();
        process(&mut watcher, turn, "one");
        let item = ItemId::new();
        assert!(receives_item(&watcher, turn, item, 0));
        assert!(!receives_item(&watcher, turn, item, 2));
        assert!(!receives_item(&watcher, TurnId::new(), item, 0));
        assert!(!watcher.wants_detail(item));
    }
    #[test]
    fn ranges_share_demand_until_the_last_lease_is_released() {
        let (mut watcher, _, _) = Watcher::new();
        let turn = TurnId::new();
        let item = ItemId::new();
        process(&mut watcher, turn, "one");
        process(&mut watcher, turn, "two");
        watcher.ranges.get_mut(&1).unwrap().remove("one");
        assert!(receives_item(&watcher, turn, item, 0));
        watcher.ranges.clear();
        assert!(!receives_item(&watcher, turn, item, 0));
    }
    #[test]
    fn only_active_tail_leases_follow_new_positions_and_release_immediately() {
        let (mut watcher, _, _) = Watcher::new();
        let turn = TurnId::new();
        let item = ItemId::new();
        process(&mut watcher, turn, "anchor");
        watcher.active.insert(turn);
        assert!(!receives_item(&watcher, turn, item, 3));
        if let ReadRange::Items(range) = watcher
            .ranges
            .get_mut(&1)
            .unwrap()
            .get_mut("anchor")
            .unwrap()
        {
            range.after = None;
        }
        assert!(receives_item(&watcher, turn, item, 3));
        watcher.ranges.clear();
        assert!(!receives_item(&watcher, turn, item, 3));
    }
    #[test]
    fn group_item_leases_never_follow_a_later_group() {
        let (mut watcher, _, _) = Watcher::new();
        let turn = TurnId::new();
        let item = ItemId::new();
        process(&mut watcher, turn, "group");
        let ranges = watcher.ranges.get_mut(&1).unwrap();
        let ReadRange::Items(mut range) = ranges.remove("group").unwrap() else {
            panic!("items range")
        };
        range.after = None;
        ranges.insert("group".into(), ReadRange::GroupItems(range));
        watcher.active.insert(turn);
        assert!(receives_item(&watcher, turn, item, 0));
        assert!(!receives_item(&watcher, turn, item, 3));
    }
    #[test]
    fn detail_demand_is_bound_to_item_identity_not_reused_position() {
        let (mut watcher, _, _) = Watcher::new();
        let turn = TurnId::new();
        let old = ItemId::new();
        let replacement = ItemId::new();
        watcher.ranges.entry(1).or_default().insert(
            "detail".into(),
            ReadRange::Detail {
                turn_id: turn,
                item_id: old,
            },
        );
        assert!(watcher.wants_detail(old));
        assert!(!watcher.wants_detail(replacement));
        watcher.ranges.clear();
        assert!(!watcher.wants_detail(old));
    }
}
