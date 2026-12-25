use super::{EngineEvent, PartChange};
use ash_core::ByteCount as Count;
use ash_core::{AppError, AshError};
use std::sync::Arc;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

const BYTES: usize = 64 * 1024 * 1024;
struct Envelope {
    event: EngineEvent,
    _budget: OwnedSemaphorePermit,
}
#[derive(Clone)]
pub struct Sender {
    sender: mpsc::Sender<Envelope>,
    bytes: Arc<Semaphore>,
}
pub struct Receiver(mpsc::Receiver<Envelope>);
pub fn channel(capacity: usize) -> (Sender, Receiver) {
    let (sender, receiver) = mpsc::channel(capacity);
    (
        Sender {
            sender,
            bytes: Arc::new(Semaphore::new(BYTES)),
        },
        Receiver(receiver),
    )
}
impl Sender {
    pub async fn send(&self, event: EngineEvent) -> Result<(), AshError> {
        let size = event_bytes(&event)?;
        if size > BYTES {
            return Err(AppError::PayloadTooLarge.into());
        }
        let budget = self
            .bytes
            .clone()
            .acquire_many_owned(size as u32)
            .await
            .map_err(|_| AppError::StorageUnavailable)?;
        self.sender
            .send(Envelope {
                event,
                _budget: budget,
            })
            .await
            .map_err(|_| AppError::StorageUnavailable.into())
    }
}
impl Receiver {
    pub async fn recv(&mut self) -> Option<EngineEvent> {
        self.0.recv().await.map(|envelope| envelope.event)
    }
    pub fn try_recv(&mut self) -> Result<EngineEvent, mpsc::error::TryRecvError> {
        self.0.try_recv().map(|envelope| envelope.event)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn event_bytes(event: &EngineEvent) -> Result<usize, AshError> {
    let mut size = Count(256);
    let mut part = |part: &ash_core::Part| {
        serde_json::to_writer(&mut size, part).map_err(|error| AshError::Storage(error.into()))
    };
    match event {
        EngineEvent::Script { input, .. } => size.0 += input.byte_len(),
        EngineEvent::Stage { parts, .. } => {
            for value in parts.iter() {
                part(value)?;
            }
        }
        EngineEvent::Tool { part: value, .. } => part(value)?,
        EngineEvent::Change { changes, .. } => {
            for change in changes {
                match change {
                    PartChange::Put(value) => serde_json::to_writer(&mut size, value)
                        .map_err(|error| AshError::Storage(error.into()))?,
                    PartChange::Append { text, .. } => size.0 = size.0.saturating_add(text.len()),
                    PartChange::Clear | PartChange::FinishReasoning { .. } => {
                        size.0 = size.0.saturating_add(64)
                    }
                }
            }
        }
        EngineEvent::Commit(request) => size.0 = size.0.saturating_add(request.part_ids.len() * 32),
        EngineEvent::Retry { .. }
        | EngineEvent::AcceptInput { .. }
        | EngineEvent::Inspect { .. }
        | EngineEvent::Inbox { .. }
        | EngineEvent::CloseInbox { .. } => {}
    }
    Ok(size.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::TurnId;
    use tokio::sync::oneshot;

    #[test]
    fn initial_input_acceptance_uses_only_bounded_metadata_budget() {
        let (reply, _receiver) = oneshot::channel();
        let event = EngineEvent::AcceptInput {
            turn_id: TurnId::new(),
            reply,
        };
        assert_eq!(event_bytes(&event).unwrap(), 256);
    }
}
