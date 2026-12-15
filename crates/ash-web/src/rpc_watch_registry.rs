use super::*;
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

const MAX_CONNECTION_WATCHES: usize = 32;

pub(super) struct WatchRegistry {
    active: Arc<Active>,
    slots: Arc<Semaphore>,
}

impl Default for WatchRegistry {
    fn default() -> Self {
        Self {
            active: Arc::default(),
            slots: Arc::new(Semaphore::new(MAX_CONNECTION_WATCHES)),
        }
    }
}

#[derive(Clone)]
struct Signals {
    stop: CancellationToken,
    finished: CancellationToken,
}

#[derive(Default)]
struct Active(Mutex<HashMap<String, Signals>>);

impl Active {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Signals>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl WatchRegistry {
    pub(super) fn reserve(&self) -> Result<OwnedSemaphorePermit, AppError> {
        self.slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| AppError::Overloaded)
    }

    // Register before the snapshot response can become visible. A failed
    // response drops the lease just like a finished pump.
    pub(super) fn register(
        &self,
        id: String,
        permit: OwnedSemaphorePermit,
        connection: &CancellationToken,
    ) -> WatchLease {
        let signals = Signals {
            stop: connection.child_token(),
            finished: CancellationToken::new(),
        };
        self.active.lock().insert(id.clone(), signals.clone());
        WatchLease {
            id,
            active: self.active.clone(),
            signals,
            permit: Some(permit),
        }
    }

    pub(super) async fn close(&self, id: &str) {
        let signals = self.active.lock().get(id).cloned();
        if let Some(signals) = signals {
            signals.stop.cancel();
            // Wait for the last possible enqueue, including watch.closed. The
            // close ACK then goes behind those frames on the same FIFO.
            signals.finished.cancelled().await;
        }
    }
}

pub(super) struct WatchLease {
    id: String,
    active: Arc<Active>,
    signals: Signals,
    permit: Option<OwnedSemaphorePermit>,
}

impl WatchLease {
    pub(super) fn stop_token(&self) -> &CancellationToken {
        &self.signals.stop
    }
}

impl Drop for WatchLease {
    fn drop(&mut self) {
        let mut active = self.active.lock();
        active.remove(&self.id);
        drop(self.permit.take());
        self.signals.finished.cancel();
    }
}
