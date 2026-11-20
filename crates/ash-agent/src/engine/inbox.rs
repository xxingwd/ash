use super::{EngineEvent, Sender};
use ash_core::{AshError, Input, MessageId, ModelItem, Part, PartBody, PartId};
use std::sync::Arc;
use tokio::sync::oneshot;

pub struct InboxInput {
    pub id: MessageId,
    pub content: Arc<Input>,
}

/// A receipt and its resolved contents share one ordered collection.
pub struct InputBatch {
    pub part_id: PartId,
    pub inputs: Vec<InboxInput>,
}
impl InputBatch {
    pub fn part(&self) -> Part {
        Part {
            id: self.part_id,
            body: PartBody::Received {
                input_ids: self.inputs.iter().map(|input| input.id).collect(),
            },
            provider: None,
        }
    }
    pub fn items(&self) -> impl Iterator<Item = Arc<ModelItem>> + '_ {
        self.inputs
            .iter()
            .map(|input| Arc::new(ModelItem::Input(input.content.clone())))
    }
}

#[derive(Clone)]
pub(super) struct Inbox {
    message_id: MessageId,
    sender: Sender,
}
impl Inbox {
    pub(super) fn new(message_id: MessageId, sender: Sender) -> Self {
        Self { message_id, sender }
    }
    pub(super) async fn receive(&self) -> Result<Option<InputBatch>, AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::Inbox {
                message_id: self.message_id,
                reply,
            })
            .await?;
        result
            .await
            .map_err(|_| ash_core::AppError::StorageUnavailable)?
    }
    pub(super) async fn close(&self) -> Result<(), AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::CloseInbox {
                message_id: self.message_id,
                reply,
            })
            .await?;
        result
            .await
            .map_err(|_| ash_core::AppError::StorageUnavailable)?
    }
}
