use std::{collections::HashSet, sync::Arc};

use ash_core::{Content, Tool, ToolContext, ToolError, ToolOutput};
use base64::Engine;
use rmcp::model::{CallToolRequestParams, JsonObject};
use rmcp::model::{CallToolResult, ContentBlock, ResourceContents};
use rmcp::serve_client;
use rmcp::service::{Peer, RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use serde::{Deserialize, Serialize};
use tracing::debug;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Option<std::collections::HashMap<String, String>>,
}

impl McpServerConfig {
    pub fn validate(&self) -> Result<(), ash_core::AshError> {
        validate_server_name(&self.name)?;
        if self.command.trim().is_empty() {
            return Err(ash_core::AshError::Config(
                "MCP command must not be empty".into(),
            ));
        }
        Ok(())
    }
}

struct McpToolAdapter {
    name: String,
    remote_name: String,
    description: String,
    schema: serde_json::Value,
    connection: Arc<McpConnection>,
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

        tool_output(result)
    }
}

fn image_content(media_type: String, data: String) -> Result<Content, ToolError> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| ToolError::Execution(format!("invalid MCP image: {error}")))?;
    let image = Content::Image {
        media_type,
        data: data.into(),
    };
    image
        .validate()
        .map_err(|error| ToolError::Execution(format!("invalid MCP image: {error}")))?;
    Ok(image)
}

fn content_block(block: ContentBlock) -> Result<Content, ToolError> {
    match block {
        ContentBlock::Text(text) => Ok(Content::Text(text.text)),
        ContentBlock::Image(image) => image_content(image.mime_type, image.data),
        ContentBlock::ResourceLink(link) => serde_json::to_string(&link)
            .map(Content::Text)
            .map_err(|error| ToolError::Execution(error.to_string())),
        ContentBlock::Resource(resource) => match resource.resource {
            ResourceContents::TextResourceContents { uri, text, .. } => {
                Ok(Content::Text(format!("{uri}\n{text}")))
            }
            ResourceContents::BlobResourceContents {
                mime_type: Some(media_type),
                blob,
                ..
            } if media_type.starts_with("image/") => image_content(media_type, blob),
            _ => Err(ToolError::Execution(
                "unsupported MCP binary resource".into(),
            )),
        },
        _ => Err(ToolError::Execution(
            "unsupported MCP content type (only text, images and resource links are supported)"
                .into(),
        )),
    }
}

fn tool_output(result: CallToolResult) -> Result<ToolOutput, ToolError> {
    let mut content = result
        .content
        .into_iter()
        .map(content_block)
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(structured) = result.structured_content {
        content.push(Content::Text(structured.to_string()));
    }
    if result.is_error.unwrap_or(false) {
        return Err(ToolError::Execution(
            ash_core::Input { content }.into_text(),
        ));
    }
    let split = content
        .iter()
        .position(|block| matches!(block, Content::Image { .. }))
        .unwrap_or(content.len());
    let attachments = content.split_off(split);
    let text = ash_core::Input { content }.into_text();
    Ok(ToolOutput::with_attachments(text, attachments))
}

struct McpConnection {
    name: String,
    peer: Peer<RoleClient>,
    _service: RunningService<RoleClient, ()>,
    tools: Vec<(String, rmcp::model::Tool)>,
}

impl McpConnection {
    async fn new(
        service: RunningService<RoleClient, ()>,
        name: String,
    ) -> Result<Self, ash_core::AshError> {
        let peer = service.peer().clone();
        let tools = peer.list_all_tools().await.map_err(|error| {
            ash_core::AshError::config(format!("MCP tool discovery failed for {name}"), error)
        })?;
        let mut names = HashSet::new();
        let mut validated = Vec::with_capacity(tools.len());
        for tool in tools {
            let local_name = local_tool_name(&name, &tool.name)?;
            if !names.insert(local_name.clone()) {
                return Err(ash_core::AshError::Config(
                    format!("duplicate MCP tool from {name}: {}", tool.name).into(),
                ));
            }
            validated.push((local_name, tool));
        }
        Ok(Self {
            name,
            peer,
            _service: service,
            tools: validated,
        })
    }
}

pub struct McpManager {
    connections: Vec<Arc<McpConnection>>,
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
        config.validate()?;
        if self
            .connections
            .iter()
            .any(|connection| connection.name == config.name)
        {
            return Err(ash_core::AshError::Config(
                format!("duplicate MCP server: {}", config.name).into(),
            ));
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
            .map_err(|e| ash_core::AshError::config("MCP spawn failed", e))?;

        let running = serve_client((), transport)
            .await
            .map_err(|e| ash_core::AshError::config("MCP init failed", e))?;

        let connection = McpConnection::new(running, config.name).await?;
        self.connections.push(Arc::new(connection));
        Ok(())
    }

    pub fn catalog(&self) -> Vec<ash_core::McpServerListing> {
        self.connections
            .iter()
            .map(|connection| {
                let info = connection.peer.peer_info();
                ash_core::McpServerListing {
                    name: connection.name.clone(),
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
    pub fn discover_tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();

        for connection in &self.connections {
            for (name, tool) in &connection.tools {
                debug!(
                    "discovered MCP tool: {} from {}",
                    tool.name, connection.name
                );
                tools.push(Arc::new(McpToolAdapter {
                    name: name.clone(),
                    remote_name: tool.name.to_string(),
                    description: tool.description.as_deref().unwrap_or_default().to_owned(),
                    schema: tool.schema_as_json_value(),
                    connection: Arc::clone(connection),
                }));
            }
        }

        tools
    }
}

fn validate_server_name(name: &str) -> Result<(), ash_core::AshError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(ash_core::AshError::Config(
            format!("MCP server name {name:?} must contain only letters, digits, '_' or '-'")
                .into(),
        ));
    }
    Ok(())
}

// Encoded components contain no '__' and cannot end in '_'.
fn encode_name(name: &str) -> String {
    name.replace('_', "_u").replace('.', "_d")
}

fn local_tool_name(server: &str, tool: &str) -> Result<String, ash_core::AshError> {
    if !(1..=128).contains(&tool.len())
        || !tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(ash_core::AshError::Config(
            format!(
                "MCP tool name {tool:?} must contain 1 to 128 letters, digits, '_', '-' or '.'"
            )
            .into(),
        ));
    }
    Ok(format!(
        "mcp_{}__{}",
        encode_name(server),
        encode_name(tool)
    ))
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
            assert!(self.0.iter().any(|name| name == request.name.as_ref()));
            Ok(CallToolResult::success(vec![ContentBlock::text(request.name.to_string())]).into())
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

    async fn mock_manager(
        server_name: &str,
        remote_names: Vec<String>,
    ) -> (McpManager, tokio::task::JoinHandle<()>) {
        let (server_transport, client_transport) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            let service = EchoServer(remote_names)
                .serve(server_transport)
                .await
                .unwrap();
            service.waiting().await.unwrap();
        });
        let running = serve_client((), client_transport).await.unwrap();
        let connection = Arc::new(
            McpConnection::new(running, server_name.into())
                .await
                .unwrap(),
        );
        (
            McpManager {
                connections: vec![connection],
            },
            server,
        )
    }

    async fn search_names(search: &dyn Tool, query: &str) -> Vec<String> {
        let output = search
            .execute(tool_context(), serde_json::json!({"query": query}))
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_str(&output.text).unwrap();
        result["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn dispatch(tools: &[Arc<dyn Tool>], name: &str) -> Result<ToolOutput, ToolError> {
        let (tool, arguments) = crate::mcp_discovery::resolve_call(
            tools.iter(),
            serde_json::json!({"name": name, "arguments": {}}),
        )?;
        tool.execute(tool_context(), arguments).await
    }

    #[tokio::test]
    async fn the_last_tool_handle_closes_its_mcp_connection_without_closing_other_runs() {
        let (manager, mut server) = mock_manager("first", vec!["echo".into()]).await;
        let (other_manager, mut other_server) = mock_manager("second", vec!["echo".into()]).await;
        let tools = manager.discover_tools();
        let other_tools = other_manager.discover_tools();
        let connection = Arc::downgrade(&manager.connections[0]);
        drop(manager);
        assert!(
            connection.upgrade().is_some(),
            "an execution's tool handles retain its connection"
        );
        assert_eq!(
            dispatch(&tools, "mcp_first__echo").await.unwrap().text,
            "echo"
        );
        assert_eq!(
            dispatch(&other_tools, "mcp_second__echo")
                .await
                .unwrap()
                .text,
            "echo"
        );
        assert!(!server.is_finished());
        drop(tools);
        assert!(connection.upgrade().is_none());
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut server)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !other_server.is_finished(),
            "closing one execution must not close another connection"
        );
        assert_eq!(
            dispatch(&other_tools, "mcp_second__echo")
                .await
                .unwrap()
                .text,
            "echo"
        );
        drop(other_tools);
        drop(other_manager);
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut other_server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn recommended_remote_names_round_trip_with_a_long_server_alias() {
        let server_name = format!("{}_", "server".repeat(32));
        let remote_names = vec![
            ".".into(),
            "-".into(),
            "_".into(),
            "query.list".into(),
            "query_list".into(),
            "query_dlist".into(),
            "x".repeat(128),
            "_".repeat(128),
        ];
        let local_names: Vec<_> = [
            "_d".into(),
            "-".into(),
            "_u".into(),
            "query_dlist".into(),
            "query_ulist".into(),
            "query_udlist".into(),
            "x".repeat(128),
            "_u".repeat(128),
        ]
        .into_iter()
        .map(|tool| format!("mcp_{}_u__{tool}", "server".repeat(32)))
        .collect();
        let (manager, server) = mock_manager(&server_name, remote_names.clone()).await;
        assert_eq!(
            manager.catalog()[0]
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect::<Vec<_>>(),
            local_names
        );
        let tools: Arc<[Arc<dyn Tool>]> = manager.discover_tools().into();
        let search = crate::mcp_discovery::search_tool(Arc::clone(&tools)).unwrap();
        assert_eq!(search_names(search.as_ref(), "").await, local_names);
        for (local, remote) in local_names.iter().zip(remote_names) {
            assert_eq!(
                search_names(search.as_ref(), local).await,
                vec![local.as_str()]
            );
            let output = dispatch(&tools, local).await.unwrap();
            assert_eq!(output.text, remote);
        }
        drop((manager, search, tools));
        tokio::time::timeout(std::time::Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn exact_search_and_calls_preserve_case_distinct_remote_names() {
        let (manager, server) = mock_manager("test", vec!["echo".into(), "Echo".into()]).await;
        let tools: Arc<[Arc<dyn Tool>]> = manager.discover_tools().into();
        let search = crate::mcp_discovery::search_tool(Arc::clone(&tools)).unwrap();
        for (local, remote) in [("mcp_test__echo", "echo"), ("mcp_test__Echo", "Echo")] {
            assert_eq!(search_names(search.as_ref(), local).await, vec![local]);
            let output = dispatch(&tools, local).await.unwrap();
            assert_eq!(output.text, remote);
        }
        assert_eq!(
            search_names(search.as_ref(), "MCP_TEST__ECHO").await,
            vec!["mcp_test__echo", "mcp_test__Echo"]
        );
        assert!(dispatch(&tools, "MCP_TEST__ECHO").await.is_err());
        drop((manager, search, tools));
        tokio::time::timeout(std::time::Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn results_preserve_block_order_images_and_structured_content() {
        let result = serde_json::from_value(serde_json::json!({
            "content": [
                {"type":"text", "text":"one"},
                {"type":"text", "text":"two"},
                {"type":"image", "mimeType":"image/png", "data":"AQID"},
                {"type":"text", "text":"after image"}
            ],
            "structuredContent": {"answer":42}
        }))
        .unwrap();
        let output = tool_output(result).unwrap();
        assert_eq!(output.text, "one\ntwo");
        assert_eq!(
            output.attachments,
            vec![
                Content::Image {
                    media_type: "image/png".into(),
                    data: vec![1, 2, 3].into()
                },
                Content::Text("after image".into()),
                Content::Text(r#"{"answer":42}"#.into())
            ]
        );
    }

    #[test]
    fn converted_results_share_the_text_budget_with_structured_content_after_images() {
        for bytes in [100 * 1024, 9 * 1024 * 1024] {
            let result = serde_json::from_value(serde_json::json!({
                "content": [
                    {"type":"text", "text":"before image"},
                    {"type":"image", "mimeType":"image/png", "data":"AQID"},
                    {"type":"text", "text":"x".repeat(bytes)},
                    {"type":"image", "mimeType":"image/jpeg", "data":"BAUG"}
                ],
                "structuredContent": {"message":"s".repeat(100 * 1024)}
            }))
            .unwrap();
            let converted = tool_output(result).unwrap();
            let images = [
                converted.attachments[0].clone(),
                converted.attachments[2].clone(),
            ];
            let Content::Text(structured) = &converted.attachments[3] else {
                panic!("structured content must be projected as text");
            };
            let expected_tail = structured[structured.len() - 16 * 1024..].to_owned();
            let output = crate::engine::limit_tool_result(Ok(converted)).unwrap();
            assert_eq!(output.text, "before image");
            assert_eq!(output.attachments[0], images[0]);
            assert_eq!(output.attachments[2], images[1]);
            assert_eq!(output.attachments[3], Content::Text(expected_tail));
            assert_eq!(
                output
                    .model_input()
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text(text) => Some(text.len()),
                        Content::Image { .. } => None,
                    })
                    .sum::<usize>(),
                crate::engine::MAX_AGENT_OUTPUT_BYTES
            );
        }
    }

    #[test]
    fn unsupported_or_malformed_content_is_reported_instead_of_returning_a_placeholder() {
        for content in [
            serde_json::json!({"type":"image", "mimeType":"image/png", "data":"!"}),
            serde_json::json!({"type":"audio", "mimeType":"audio/wav", "data":"AQID"}),
        ] {
            let result = serde_json::from_value(serde_json::json!({"content":[content]})).unwrap();
            assert!(tool_output(result).is_err());
        }
    }

    #[test]
    fn direct_images_reject_unsupported_formats_and_empty_payloads() {
        for (media_type, data, expected) in [
            ("image/svg+xml", "AQID", "unsupported image media type"),
            ("image/bmp", "AQID", "unsupported image media type"),
            ("image/png", "", "image must not be empty"),
        ] {
            let result = serde_json::from_value(serde_json::json!({"content": [{
                "type": "image", "mimeType": media_type, "data": data
            }]}))
            .unwrap();
            assert!(matches!(
                tool_output(result),
                Err(ToolError::Execution(message)) if message.contains(expected)
            ));
        }
    }

    #[test]
    fn embedded_images_reject_unsupported_formats_empty_payloads_and_invalid_base64() {
        for (media_type, blob, expected) in [
            ("image/svg+xml", "AQID", "unsupported image media type"),
            ("image/bmp", "AQID", "unsupported image media type"),
            ("image/png", "", "image must not be empty"),
            ("image/png", "!", "invalid MCP image"),
        ] {
            let result = serde_json::from_value(serde_json::json!({"content": [{
                "type": "resource", "resource": {
                    "uri": "file:///image", "mimeType": media_type, "blob": blob
                }
            }]}))
            .unwrap();
            assert!(matches!(
                tool_output(result),
                Err(ToolError::Execution(message)) if message.contains(expected)
            ));
        }
    }

    #[test]
    fn direct_and_embedded_images_accept_the_same_formats_as_inputs() {
        for media_type in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            for block in [
                serde_json::json!({"type": "image", "mimeType": media_type, "data": "AQID"}),
                serde_json::json!({"type": "resource", "resource": {
                    "uri": "file:///image", "mimeType": media_type, "blob": "AQID"
                }}),
            ] {
                let result =
                    serde_json::from_value(serde_json::json!({"content": [block]})).unwrap();
                let output = tool_output(result).unwrap();
                assert_eq!(
                    output.attachments,
                    vec![Content::Image {
                        media_type: media_type.into(),
                        data: vec![1, 2, 3].into(),
                    }]
                );
            }
        }
    }

    #[test]
    fn local_names_encode_underscores_without_ambiguous_boundaries() {
        let components = [
            "a", "a_", "_a", "a__", "a_u", "a-b", "_b", "b", ".", "a.b", "a_db",
        ];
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

    #[test]
    fn server_aliases_keep_their_existing_character_restrictions() {
        for name in ["bad.name", "bad name", "bad/name", "", "é"] {
            let config = McpServerConfig {
                name: name.into(),
                command: "mock".into(),
                args: Vec::new(),
                env: None,
            };
            assert!(config.validate().is_err(), "accepted server alias {name:?}");
        }
    }

    #[tokio::test]
    async fn connection_rejects_invalid_duplicate_and_overlong_tool_names() {
        for names in [
            vec!["bad name".into()],
            vec!["bad/name".into()],
            vec!["écho".into()],
            vec![String::new()],
            vec!["echo".into(), "echo".into()],
            vec!["x".repeat(129)],
        ] {
            let (server_transport, client_transport) = tokio::io::duplex(4096);
            let server = tokio::spawn(async move {
                let service = EchoServer(names).serve(server_transport).await.unwrap();
                let _ = service.waiting().await;
            });
            let running = serve_client((), client_transport).await.unwrap();
            assert!(matches!(
                McpConnection::new(running, "test".into()).await,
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
            connections: vec![Arc::new(
                McpConnection::new(running, "test".into()).await.unwrap(),
            )],
        };

        let tools = manager.discover_tools();
        assert_eq!(tools[0].name(), "mcp_test__echo");
        drop(manager);
        let output = tools[0]
            .execute(tool_context(), serde_json::json!({}))
            .await
            .unwrap();

        assert_eq!(output.text, "echo");
        drop(tools);
        tokio::time::timeout(std::time::Duration::from_secs(1), server)
            .await
            .unwrap()
            .unwrap();
    }
}
