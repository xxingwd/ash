use super::*;

impl Runtime {
    fn live_timeline_facts(
        &self,
        session: SessionId,
        turn: TurnId,
    ) -> Vec<crate::storage::timeline::Fact> {
        self.active
            .get(&session)
            .filter(|active| active.turn.id == turn)
            .map(|active| active.temporary_parts.timeline_facts(turn))
            .unwrap_or_default()
    }

    pub(super) async fn subscribe(
        &mut self,
        observer: u64,
        registration: u64,
        scope: Scope,
        history_limit: crate::HistoryLimit,
    ) -> Result<()> {
        let watcher = self.watchers.get(&observer).ok_or(AppError::NotFound)?;
        if watcher.scopes.contains_key(&registration) {
            return Err(AppError::Overloaded.into());
        }
        self.flush_messages();
        let snapshot = self
            .snapshot_with_limit(scope.clone(), history_limit)
            .await?;
        let watcher = self.watchers.get_mut(&observer).ok_or(AppError::NotFound)?;
        let root = snapshot
            .sessions
            .iter()
            .find(|v| matches!(&scope, Scope::Session {session_id} if *session_id==v.session.id))
            .map(|v| v.session.root_id);
        watcher
            .scopes
            .insert(registration, (scope, root, history_limit));
        if let Err(error) = watcher.install_snapshot(registration, snapshot) {
            self.watchers.remove(&observer);
            return Err(error);
        }
        Ok(())
    }
    pub(super) fn prune_observer(&mut self, observer: u64) {
        if let Some(watcher) = self.watchers.get_mut(&observer) {
            watcher.active.retain(|id| watcher.ranges.values().any(|ranges| ranges.values().any(|range| range.contains(id)))
                || self.active.values().any(|active| active.turn.id == *id && watcher.scopes.values().any(|(scope, _, _)| matches!(scope, Scope::Session { session_id } if *session_id == active.session.id))));
        }
    }
    pub(super) fn queue_read(&mut self, read: PendingRead) -> Result<()> {
        if read.request_id.is_empty() || read.request_id.len() > 128 {
            return Err(AppError::Conflict.into());
        }
        let scope = self
            .watchers
            .get(&read.observer)
            .and_then(|watcher| watcher.scopes.get(&read.registration))
            .ok_or(AppError::NotFound)?;
        if !matches!(scope.0, Scope::Session { .. }) {
            return Err(AppError::Forbidden.into());
        }
        if self.reads.len() >= 64 {
            return Err(AppError::Overloaded.into());
        }
        if self.reads.iter().any(|old| {
            old.observer == read.observer
                && old.registration == read.registration
                && old.request_id == read.request_id
        }) {
            return Err(AppError::Conflict.into());
        }
        self.reads.push_back(read);
        Ok(())
    }
    pub(super) async fn read(
        &mut self,
        observer: u64,
        registration: u64,
        request_id: String,
        request: crate::ReadRequest,
    ) -> Result<()> {
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(AppError::Conflict.into());
        }
        let watcher = self.watchers.get(&observer).ok_or(AppError::NotFound)?;
        let (scope, root, _) = watcher
            .scopes
            .get(&registration)
            .ok_or(AppError::NotFound)?;
        let Scope::Session { session_id } = scope else {
            return Err(AppError::Forbidden.into());
        };
        let session = *session_id;
        let root = root.ok_or(AppError::NotFound)?;
        if watcher
            .ranges
            .get(&registration)
            .is_some_and(|ranges| ranges.len() >= 128)
        {
            return Err(AppError::Overloaded.into());
        }
        self.flush_messages();
        if let crate::ReadRequest::Timeline {
            session_id,
            turn_id,
            ..
        } = &request
        {
            if let Some(active) = self
                .active
                .get_mut(session_id)
                .filter(|active| active.turn.id == *turn_id)
            {
                active.temporary_parts.timeline_changed(*turn_id);
            }
        }
        let mut item_lease = None;
        let result = match request {
            crate::ReadRequest::DebugTurns {
                session_id,
                branch_id,
                before,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .store
                    .debug_turns(session_id, branch_id, before)
                    .await
                    .map(|page| crate::ReadPage::DebugTurns { page }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::DebugItems {
                session_id,
                branch_id,
                turn_id,
                position,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .store
                    .debug_items(session_id, branch_id, turn_id, position)
                    .await
                    .map(|page| crate::ReadPage::DebugItems { page }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::DebugItemDetail {
                session_id,
                branch_id,
                item_id,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .store
                    .debug_item_detail(session_id, branch_id, item_id)
                    .await
                    .map(|detail| crate::ReadPage::DebugItemDetail { detail }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::History {
                branch_id,
                position,
                limit,
            } => self
                .store
                .history_page(session, branch_id, position, limit)
                .await
                .map(|mut page| {
                    if let Some(active) = self.active.get(&session) {
                        Self::overlay_history(&mut page, active);
                    }
                    crate::ReadPage::History { page }
                }),
            crate::ReadRequest::Timeline {
                session_id,
                turn_id,
                position,
            } => {
                let live_facts = self.live_timeline_facts(session_id, turn_id);
                self.store
                    .timeline_page(root, session_id, turn_id, position, live_facts)
                    .await
                    .and_then(|page| {
                        Self::materialize_timeline(self.active.get(&session_id), turn_id, page)
                    })
            }
            crate::ReadRequest::GroupItems {
                session_id,
                turn_id,
                group,
                position,
            } => {
                let live_facts = self.live_timeline_facts(session_id, turn_id);
                self.store
                    .group_items_page(root, session_id, turn_id, group, position, live_facts)
                    .await
                    .and_then(|page| self.materialize_item_page(session_id, page))
                    .map(|page| {
                        item_lease = Some(ReadRange::GroupItems(page.range.clone()));
                        crate::ReadPage::Items { page }
                    })
            }
            crate::ReadRequest::ItemDetail {
                session_id,
                item_id,
            } => match self.store.session(session_id).await {
                Ok(target) if target.root_id == root => self
                    .item_detail(session_id, item_id)
                    .await
                    .map(|detail| crate::ReadPage::ItemDetail {
                        range_id: uuid::Uuid::new_v4().to_string(),
                        detail,
                    }),
                Ok(_) => Err(AppError::Forbidden.into()),
                Err(error) => Err(error),
            },
            crate::ReadRequest::Queue { branch_id, after } => self
                .store
                .queue_page(session, branch_id, after)
                .await
                .map(|page| crate::ReadPage::Queue {
                    range_id: uuid::Uuid::new_v4().to_string(),
                    page,
                }),
        };
        let page = result.unwrap_or_else(|error| crate::ReadPage::Error {
            error: crate::ReadError {
                kind: match &error {
                    AshError::App(kind) => *kind,
                    _ => AppError::StorageUnavailable,
                },
                message: error.to_string(),
            },
        });
        let range = match &page {
            crate::ReadPage::History { page } => Some((
                page.range.range_id.clone(),
                ReadRange::Turns(page.range.turn_ids.iter().copied().collect()),
            )),
            crate::ReadPage::Timeline { page } => Some((
                page.range.range_id.clone(),
                ReadRange::Timeline {
                    turn_id: page.range.turn_id,
                    direct: page
                        .rows
                        .iter()
                        .filter_map(|row| match row {
                            crate::TimelineRow::Item { item } => Some(item.id),
                            _ => None,
                        })
                        .collect(),
                },
            )),
            crate::ReadPage::Items { page } => {
                item_lease.map(|lease| (page.range.range_id.clone(), lease))
            }
            crate::ReadPage::ItemDetail { range_id, detail } => Some((
                range_id.clone(),
                ReadRange::Detail {
                    turn_id: detail.turn_id,
                    item_id: detail.id,
                },
            )),
            crate::ReadPage::Queue { range_id, page } => Some((
                range_id.clone(),
                ReadRange::Turns(page.turns.iter().map(|turn| turn.id).collect()),
            )),
            // Debug reads are durable snapshots, not live leases; a branch prefix
            // must not acquire updates from the active tail beyond that prefix.
            crate::ReadPage::DebugTurns { .. }
            | crate::ReadPage::DebugItems { .. }
            | crate::ReadPage::DebugItemDetail { .. }
            | crate::ReadPage::Error { .. } => None,
        };
        let active_ids = range
            .as_ref()
            .map(|(_, range)| {
                self.active
                    .values()
                    .map(|active| active.turn.id)
                    .filter(|id| range.contains(id))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let watcher = self.watchers.get_mut(&observer).ok_or(AppError::NotFound)?;
        watcher.send(Observed::Page {
            registration,
            request_id,
            page,
            budget: None,
        })?;
        watcher.active.extend(active_ids);
        if let Some((range_id, range)) = range {
            watcher
                .ranges
                .entry(registration)
                .or_default()
                .insert(range_id, range);
        }
        Ok(())
    }
}
