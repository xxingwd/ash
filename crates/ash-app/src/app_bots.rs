//! Bot configuration and lifecycle operations exposed by App.
use super::{App, Result};
use crate::{
    bots::{validate_config, BotMutation},
    BotConfiguration, CreateBot,
};
use ash_core::{AppError, AshError, SessionId};

pub use crate::storage::bot_management::BotView;

const MAX_CONFIG_BYTES: usize = 64 * 1024;

fn config_bytes(value: &impl serde::Serialize) -> Result<usize> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| AshError::Config(error.into()))?
        .len();
    if bytes > MAX_CONFIG_BYTES {
        return Err(AppError::PayloadTooLarge.into());
    }
    Ok(bytes)
}

impl App {
    pub async fn bots(&self) -> Result<Vec<BotView>> {
        self.ensure_open()?;
        self.store.read_bots(None).await
    }

    pub async fn bot(&self, id: SessionId) -> Result<BotView> {
        self.ensure_open()?;
        self.store
            .read_bots(Some(id))
            .await?
            .pop()
            .ok_or(AppError::NotFound.into())
    }

    /// Create a Bot and provision its dedicated workspace on a persistent host.
    pub async fn create_bot(&self, mut request: CreateBot) -> Result<BotView> {
        self.ensure_open()?;
        request.config = validate_config(request.config)?;
        let permit = self.write_budget(config_bytes(&request)?)?;
        self.store
            .create_bot(request, self.model_route.clone(), permit)
            .await
    }

    pub async fn update_bot(
        &self,
        id: SessionId,
        config: BotConfiguration,
        expected_revision: u64,
    ) -> Result<BotView> {
        self.ensure_open()?;
        let config = validate_config(config)?;
        let permit = self.write_budget(config_bytes(&config)?)?;
        self.store
            .mutate_bot(
                id,
                BotMutation::Configure {
                    config: Box::new(config),
                    revision: expected_revision,
                },
                self.model_route.clone(),
                permit,
            )
            .await
    }

    /// Permanently remove a disabled, settled Web Bot and its managed children, not their files.
    pub async fn delete_bot(&self, id: SessionId, expected_revision: u64) -> Result<()> {
        self.ensure_open()?;
        self.store.delete_bot(id, expected_revision).await
    }

    /// A successful pause has revoked dispatch; active tasks settle asynchronously.
    pub async fn set_bot_enabled(&self, id: SessionId, enabled: bool) -> Result<BotView> {
        self.ensure_open()?;
        self.store
            .mutate_bot(
                id,
                BotMutation::Enable(enabled),
                self.model_route.clone(),
                None,
            )
            .await
    }
}
