//! Host-owned runtime capabilities, separate from a Session's durable AgentConfig.
use crate::{runtime::Queued, AppConfig};
use ash_agent::Profile;
use ash_core::{Extension, Tool};
use std::sync::Arc;
use tokio::sync::{mpsc, Semaphore};

/// Trusted runtime resources for one App, not a serializable agent definition.
///
/// The default preserves file tools, Instructions, Skills, MCP and Collaboration.
/// A custom harness installs only supplied tools/extensions. Both retain the
/// project's working-directory Environment and the same execution/confirmation loop.
/// Session definitions remain complete AgentConfig snapshots; reopen must supply
/// the capabilities they reference again. Strict profiles reject missing tools.
#[derive(Clone)]
pub struct Harness {
    pub(crate) builtins: bool,
    tools: Vec<Arc<dyn Tool>>,
    extensions: Vec<Arc<dyn Extension>>,
}

impl Default for Harness {
    fn default() -> Self {
        Self {
            builtins: true,
            tools: Vec::new(),
            extensions: Vec::new(),
        }
    }
}

impl Harness {
    /// Use explicit capabilities without loading product Instructions/Skills/MCP
    /// settings or granting built-in file/collaboration tools.
    pub fn custom(tools: Vec<Arc<dyn Tool>>, extensions: Vec<Arc<dyn Extension>>) -> Self {
        Self {
            builtins: false,
            tools,
            extensions,
        }
    }

    /// Add host capabilities; Profile tool selection still applies during preparation.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<Arc<dyn Tool>>) -> Self {
        self.tools.extend(tools);
        self
    }

    /// Add preparation sources with the existing Extension refresh/cancellation contract.
    #[must_use]
    pub fn with_extensions(mut self, extensions: Vec<Arc<dyn Extension>>) -> Self {
        self.extensions.extend(extensions);
        self
    }
}

/// The capability boundary selected by Runtime at admission.
struct Builtins {
    mcp: Arc<crate::extensions::Mcp>,
    skills: Arc<crate::extensions::Skills>,
}

pub(crate) struct Resources {
    pub config: Arc<AppConfig>,
    sender: mpsc::WeakSender<Queued>,
    bytes: Arc<Semaphore>,
    builtins: Option<Builtins>,
    pub(crate) extension_settings: Arc<tokio::sync::Mutex<bool>>,
    tools: Vec<Arc<dyn Tool>>,
    extensions: Vec<Arc<dyn Extension>>,
}

impl Resources {
    pub fn new(
        config: Arc<AppConfig>,
        sender: mpsc::WeakSender<Queued>,
        bytes: Arc<Semaphore>,
        harness: Harness,
    ) -> Self {
        let Harness {
            builtins,
            tools,
            extensions,
        } = harness;
        let builtins = builtins.then(|| Builtins {
            mcp: Arc::new(crate::extensions::Mcp::new(config.clone())),
            skills: Arc::new(crate::extensions::Skills::new(config.clone())),
        });
        Self {
            config,
            sender,
            bytes,
            builtins,
            extension_settings: Default::default(),
            tools,
            extensions,
        }
    }

    pub(crate) fn host_tool_endpoint(&self) -> crate::host_tools::Endpoint {
        crate::host_tools::Endpoint {
            sender: self.sender.clone(),
            bytes: self.bytes.clone(),
        }
    }

    pub(crate) fn has_builtin_extensions(&self) -> bool {
        self.builtins.is_some()
    }

    pub(crate) fn item_sources(
        &self,
        profile: Option<&Profile>,
        prompt: ash_agent::PromptContext,
    ) -> crate::execution::ConfiguredSources {
        use crate::extensions::Revalidate;
        let mut extensions: Vec<Arc<dyn Extension>> = Vec::new();
        if let Some(builtins) = &self.builtins {
            extensions.push(Arc::new(Revalidate(builtins.skills.with_profile(profile))));
            extensions.push(Arc::new(Revalidate(builtins.mcp.with_profile(profile))));
        }
        extensions.extend(self.extensions.iter().cloned());
        crate::execution::ConfiguredSources {
            prompt,
            extensions,
            tools: self.tools.clone(),
        }
    }

    pub fn refresh_skills(&self) {
        if let Some(builtins) = &self.builtins {
            builtins.skills.refresh();
        }
    }

    pub fn refresh_mcp(&self) {
        if let Some(builtins) = &self.builtins {
            builtins.mcp.refresh();
        }
    }

    pub async fn close(&self) {
        *self.extension_settings.lock().await = true;
        if let Some(builtins) = &self.builtins {
            builtins.mcp.close().await;
        }
    }
}
