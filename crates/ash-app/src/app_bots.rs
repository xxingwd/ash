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
    fn bot_default_model(&self) -> std::sync::Arc<str> {
        if self.resources.host.settings {
            self.catalog.read().selected.as_str().into()
        } else {
            self.model_route.clone()
        }
    }

    fn bot_view(&self, mut view: BotView) -> BotView {
        self.resources
            .host
            .extend_bot_tools(&mut view.configuration.profile.tools);
        view
    }

    pub async fn bots(&self) -> Result<Vec<BotView>> {
        self.ensure_open()?;
        Ok(self
            .store
            .read_bots(None)
            .await?
            .into_iter()
            .map(|view| self.bot_view(view))
            .collect())
    }

    pub async fn bot(&self, id: SessionId) -> Result<BotView> {
        self.ensure_open()?;
        self.store
            .read_bots(Some(id))
            .await?
            .pop()
            .map(|view| self.bot_view(view))
            .ok_or(AppError::NotFound.into())
    }

    /// Create a Bot and provision its dedicated workspace on a persistent host.
    pub async fn create_bot(&self, mut request: CreateBot) -> Result<BotView> {
        self.ensure_open()?;
        request.config = validate_config(request.config)?;
        if let Some(model) = &request.config.model {
            self.validate_model(model)?;
        }
        let permit = self.write_budget(config_bytes(&request)?)?;
        self.store
            .create_bot(request, self.bot_default_model(), permit)
            .await
            .map(|view| self.bot_view(view))
    }

    pub async fn update_bot(
        &self,
        id: SessionId,
        config: BotConfiguration,
        expected_revision: u64,
    ) -> Result<BotView> {
        self.ensure_open()?;
        let config = validate_config(config)?;
        if let Some(model) = &config.model {
            self.validate_model(model)?;
        }
        let permit = self.write_budget(config_bytes(&config)?)?;
        self.store
            .mutate_bot(
                id,
                BotMutation::Configure {
                    config: Box::new(config),
                    revision: expected_revision,
                },
                self.bot_default_model(),
                permit,
            )
            .await
            .map(|view| self.bot_view(view))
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
            .map(|view| self.bot_view(view))
    }
}
