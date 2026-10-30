use std::{collections::HashSet, sync::Arc};

use ash_core::{Tool, ToolContext, ToolError, ToolOutput};
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::serve_client;
use rmcp::service::{Peer, RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use serde::{Deserialize, Serialize};
use tracing::debug;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Option<std::collections::HashMap<String, String>>,
}

struct McpToolAdapter {
    name: String,
    remote_name: String,
    description: String,
    schema: serde_json::Value,
    connection: Arc<McpConnection>,
}

impl McpToolAdapter {
    const fn new(
        name: String,
        remote_name: String,
        description: String,
        schema: serde_json::Value,
        connection: Arc<McpConnection>,
    ) -> Self {
        Self {
            name,
            remote_name,
            description,
            schema,
            connection,
        }
    }
}

#[async_trait::async_trait]
impl Tool for McpToolAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> serde_json::Value {
        self.schema.clone()
    }

    async fn execute(
        &self,
        ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let arguments: Option<JsonObject> = serde_json::from_value(args)
            .map_err(|error| ToolError::Execution(format!("invalid args: {error}")))?;

        let mut request = CallToolRequestParams::new(self.remote_name.clone());
        if let Some(arguments) = arguments {
            request = request.with_arguments(arguments);
        }
        let result = ctx
            .run(self.connection.peer.call_tool(request))
            .await?
            .map_err(|error| ToolError::Execution(format!("MCP call failed: {error}")))?;

        let output = result
            .content
            .iter()
            .map(|item| {
                item.as_text()
                    .map_or("[non-text content]", |text| text.text.as_str())
            })
            .collect::<String>();

        if result.is_error.unwrap_or(false) {
            Err(ToolError::Execution(output))
        } else {
            Ok(output.into())
        }
    }
}

struct McpConnection {
    peer: Peer<RoleClient>,
    _service: RunningService<RoleClient, ()>,
    tools: Vec<(String, rmcp::model::Tool)>,
}

impl McpConnection {
    async fn new(
        service: RunningService<RoleClient, ()>,
        server: &str,
    ) -> Result<Self, ash_core::AshError> {
        let peer = service.peer().clone();
        let tools = peer.list_all_tools().await.map_err(|error| {
            ash_core::AshError::Config(format!("MCP tool discovery failed for {server}: {error}"))
        })?;
        let mut names = HashSet::new();
        let mut validated = Vec::with_capacity(tools.len());
        for tool in tools {
            let name = local_tool_name(server, &tool.name)?;
            if !names.insert(name.clone()) {
                return Err(ash_core::AshError::Config(format!(
                    "duplicate MCP tool from {server}: {}",
                    tool.name
                )));
            }
            validated.push((name, tool));
        }
        Ok(Self {
            peer,
            _service: service,
            tools: validated,
        })
    }
}

pub struct McpManager {
    connections: Vec<(McpServerConfig, Arc<McpConnection>)>,
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpManager {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            connections: Vec::new(),
        }
    }

    /// Connect to an MCP server and keep the connection in this pool.
    ///
    /// # Errors
    ///
    /// Returns `AshError` when the server process cannot be started or the
    /// handshake fails.
    pub async fn connect(&mut self, config: McpServerConfig) -> Result<(), ash_core::AshError> {
        self.connect_at(config, None).await
    }

    pub async fn connect_in(
        &mut self,
        config: McpServerConfig,
        directory: &std::path::Path,
    ) -> Result<(), ash_core::AshError> {
        self.connect_at(config, Some(directory)).await
    }

    async fn connect_at(
        &mut self,
        config: McpServerConfig,
        directory: Option<&std::path::Path>,
    ) -> Result<(), ash_core::AshError> {
        validate_name(&config.name, "server")?;
        if self
            .connections
            .iter()
            .any(|(existing, _)| existing.name == config.name)
        {
            return Err(ash_core::AshError::Config(format!(
                "duplicate MCP server: {}",
                config.name
            )));
        }
        let mut cmd = tokio::process::Command::new(&config.command);
        cmd.args(&config.args).kill_on_drop(true);
        if let Some(directory) = directory {
            cmd.current_dir(directory);
        }

        if let Some(env) = &config.env {
            cmd.envs(env);
        }

        let transport = TokioChildProcess::new(cmd)
            .map_err(|e| ash_core::AshError::Config(format!("MCP spawn failed: {e}")))?;

        let running = serve_client((), transport)
            .await
            .map_err(|e| ash_core::AshError::Config(format!("MCP init failed: {e}")))?;

        let connection = McpConnection::new(running, &config.name).await?;
        self.connections.push((config, Arc::new(connection)));
        Ok(())
    }

    pub fn catalog(&self) -> Vec<ash_core::McpServerListing> {
        self.connections
            .iter()
            .map(|(config, connection)| {
                let info = connection.peer.peer_info();
                ash_core::McpServerListing {
                    name: config.name.clone(),
                    description: info
                        .as_ref()
                        .and_then(|info| info.server_info.as_ref())
                        .map(|info| info.name.clone())
                        .unwrap_or_default(),
                    instructions: info
                        .and_then(|info| info.instructions.clone())
                        .unwrap_or_default(),
                    tools: connection
                        .tools
                        .iter()
                        .map(|(name, tool)| ash_core::CatalogEntry {
                            name: name.clone(),
                            description: tool
                                .description
                                .as_deref()
                                .unwrap_or_default()
                                .chars()
                                .take(200)
                                .collect(),
                        })
                        .collect(),
                }
            })
            .collect()
    }
    pub async fn discover_tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();

        for (config, connection) in &self.connections {
            for (name, tool_info) in connection.tools.iter().cloned() {
                let schema = tool_info.schema_as_json_value();

                debug!(
                    "discovered MCP tool: {} from {}",
                    tool_info.name, config.name
                );

                tools.push(Arc::new(McpToolAdapter::new(
                    name,
                    tool_info.name.to_string(),
                    tool_info.description.unwrap_or_default().to_string(),
                    schema,
                    Arc::clone(connection),
                )));
            }
        }

        tools
    }
}

fn validate_name(name: &str, kind: &str) -> Result<(), ash_core::AshError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(ash_core::AshError::Config(format!(
            "MCP {kind} name {name:?} must contain only letters, digits, '_' or '-'"
        )));
    }
    Ok(())
}

// Encoded components contain no '__' and cannot end in '_'.
fn encode_name(name: &str) -> String {
    name.replace('_', "_u")
}

fn local_tool_name(server: &str, tool: &str) -> Result<String, ash_core::AshError> {
    validate_name(tool, "tool")?;
    let name = format!("mcp_{}__{}", encode_name(server), encode_name(tool));
    if name.len() > 64 {
        return Err(ash_core::AshError::Config(format!(
            "MCP tool name exceeds 64 bytes: {name}"
        )));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use ash_core::{CancellationToken, ToolContext};
    use rmcp::{
        model::{
            CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
            ServerCapabilities, ServerInfo, Tool as McpTool,
        },
        service::{RequestContext, RoleServer},
        ServerHandler, ServiceExt,
    };

    use super::*;

    #[derive(Clone)]
    struct EchoServer(Vec<String>);

    impl ServerHandler for EchoServer {
        fn get_info(&self) -> ServerInfo {
            ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
        }

        async fn list_tools(
            &self,
            _request: Option<rmcp::model::PaginatedRequestParams>,
            _context: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, rmcp::ErrorData> {
            Ok(ListToolsResult {
                tools: self
                    .0
                    .iter()
                    .map(|name| {
                        McpTool::new(name.clone(), "Echo a fixed response", JsonObject::new())
                    })
                    .collect(),
                ..Default::default()
            })
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            _context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, rmcp::ErrorData> {
            assert_eq!(request.name, "echo");
            Ok(CallToolResult::success(vec![ContentBlock::text("connected")]).into())
        }
    }

    fn tool_context() -> ToolContext {
        ToolContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            part_id: ash_core::PartId::new(),
            cancellation: CancellationToken::new(),
            deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(1)),
        }
    }

    #[test]
    fn local_names_encode_underscores_without_ambiguous_boundaries() {
        let components = ["a", "a_", "_a", "a__", "a_u", "a-b", "_b", "b"];
        let mut names = HashSet::new();
        for server in components {
            for tool in components {
                assert!(names.insert(local_tool_name(server, tool).unwrap()));
            }
        }
        assert_ne!(
            local_tool_name("a", "_b").unwrap(),
            local_tool_name("a_", "b").unwrap()
        );
        assert_eq!(local_tool_name("test", "echo").unwrap(), "mcp_test__echo");
    }

    #[tokio::test]
    async fn connection_rejects_invalid_duplicate_and_overlong_tool_names() {
        for names in [
            vec!["bad name".into()],
            vec!["bad/name".into()],
            vec![String::new()],
            vec!["echo".into(), "echo".into()],
            vec!["x".repeat(64)],
        ] {
            let (server_transport, client_transport) = tokio::io::duplex(4096);
            let server = tokio::spawn(async move {
                let service = EchoServer(names).serve(server_transport).await.unwrap();
                let _ = service.waiting().await;
            });
            let running = serve_client((), client_transport).await.unwrap();
            assert!(matches!(
                McpConnection::new(running, "test").await,
                Err(ash_core::AshError::Config(_))
            ));
            tokio::time::timeout(std::time::Duration::from_secs(1), server)
                .await
                .unwrap()
                .unwrap();
        }
    }

    #[tokio::test]
    async fn tool_calls_observe_cancellation() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let context = ToolContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            part_id: ash_core::PartId::new(),
            cancellation,
            deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(1)),
        };

        let result = context.run(std::future::pending::<()>()).await;

        assert!(matches!(result, Err(ToolError::Cancelled)));
    }

    #[tokio::test]
    async fn tool_calls_observe_deadlines() {
        let context = ToolContext {
            session_id: ash_core::SessionId::new(),
            message_id: ash_core::MessageId::new(),
            part_id: ash_core::PartId::new(),
            cancellation: CancellationToken::new(),
            deadline: Some(std::time::Instant::now()),
        };
        let result = context.run(std::future::pending::<()>()).await;

        assert!(matches!(result, Err(ToolError::DeadlineExceeded)));
    }

    #[tokio::test]
    async fn discovered_tools_keep_the_mcp_connection_alive() {
        let (server_transport, client_transport) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let service = EchoServer(vec!["echo".into()])
                .serve(server_transport)
                .await
                .unwrap();
            service.waiting().await.unwrap();
        });
        let running = serve_client((), client_transport).await.unwrap();
        let manager = McpManager {
            connections: vec![(
                McpServerConfig {
                    name: "test".to_string(),
                    command: String::new(),
                    args: Vec::new(),
                    env: None,
                },
                Arc::new(McpConnection::new(running, "test").await.unwrap()),
            )],
        };

        let tools = manager.discover_tools().await;
        assert_eq!(tools[0].name(), "mcp_test__echo");
        drop(manager);
        let output = tools[0]
            .execute(tool_context(), serde_json::json!({}))
            .await
            .unwrap();

        assert_eq!(output.text, "connected");
        drop(tools);
        tokio::time::timeout(std::time::Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }
}
