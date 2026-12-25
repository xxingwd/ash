use super::{EngineEvent, Sender};
use ash_core::{AshError, Input, ItemId, ModelItem, Part, PartBody, PartId, TurnId};
use std::sync::Arc;
use tokio::sync::oneshot;

pub struct InboxInput {
    pub id: ItemId,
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
            parent_tool_id: None,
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
    turn_id: TurnId,
    sender: Sender,
}
impl Inbox {
    pub(super) fn new(turn_id: TurnId, sender: Sender) -> Self {
        Self { turn_id, sender }
    }
    pub(super) async fn receive(&self) -> Result<Option<InputBatch>, AshError> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(EngineEvent::Inbox {
                turn_id: self.turn_id,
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
                turn_id: self.turn_id,
                reply,
            })
            .await?;
        result
            .await
            .map_err(|_| ash_core::AppError::StorageUnavailable)?
    }
}
