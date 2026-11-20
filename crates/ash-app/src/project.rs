use anyhow::{Context, Result};
use ash_core::{AshError, ContextUpdate, PrepareOutput, ToolContribution, ToolPolicy};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Weak},
};
use tokio::sync::Mutex;

type McpSlot = Arc<Mutex<Weak<SelectedMcp>>>;
type McpCells = HashMap<McpKey, McpSlot>;
#[cfg(unix)]
type DirectoryIdentity = (u64, u64);
#[cfg(not(unix))]
type DirectoryIdentity = same_file::Handle;

fn directory_identity(path: &std::path::Path) -> std::io::Result<DirectoryIdentity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path)?;
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    same_file::Handle::from_path(path)
}

#[derive(PartialEq, Eq, Hash)]
struct McpKey {
    directory: PathBuf,
    // Cache identity, not a sandbox or an atomic filesystem binding.
    resource: DirectoryIdentity,
    configuration: String,
}

pub(crate) struct SelectedMcp {
    pub output: PrepareOutput,
    // Keep the selected connections alive even when a server exports no tools.
    _manager: ash_agent::McpManager,
}

#[derive(Default)]
pub(crate) struct McpResources {
    connections: Mutex<McpCells>,
}

impl McpResources {
    pub async fn get(
        &self,
        directory: &std::path::Path,
        servers: Vec<ash_agent::McpServerConfig>,
    ) -> Result<Arc<SelectedMcp>, AshError> {
        // Value canonicalizes object keys, including the server environment.
        let configuration = serde_json::to_value(&servers)
            .and_then(|value| serde_json::to_string(&value))
            .map_err(|error| AshError::Config(error.into()))?;
        let path = directory.to_path_buf();
        let resource = tokio::task::spawn_blocking(move || directory_identity(&path))
            .await
            .map_err(|error| AshError::Config(error.into()))??;
        let key = McpKey {
            directory: directory.to_path_buf(),
            resource,
            configuration,
        };
        let slot = {
            let mut connections = self.connections.lock().await;
            // Slots only contain weak references. Remove idle slots so paths and
            // server credentials do not accumulate after their snapshot is gone.
            retain_live(&mut connections);
            connections
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(Weak::new())))
                .clone()
        };
        let mut cached = slot.lock().await;
        if let Some(selected) = cached.upgrade() {
            return Ok(selected);
        }
        let mut manager = ash_agent::McpManager::new();
        for server in servers {
            manager.connect_in(server, directory).await?;
        }
        let selected = Arc::new(SelectedMcp {
            output: PrepareOutput {
                sections: vec![ContextUpdate::McpCatalog {
                    servers: manager.catalog(),
                }],
                tools: Some(ToolContribution {
                    tools: manager.discover_tools(),
                    policy: ToolPolicy::Mcp,
                }),
            },
            _manager: manager,
        });
        *cached = Arc::downgrade(&selected);
        Ok(selected)
    }

    pub async fn clear(&self) {
        self.connections.lock().await.clear();
    }

    pub fn prune(&self) {
        if let Ok(mut connections) = self.connections.try_lock() {
            retain_live(&mut connections);
        }
    }
}

fn retain_live(connections: &mut McpCells) {
    connections.retain(|_, slot| {
        if Arc::strong_count(slot) > 1 {
            return true;
        }
        match slot.try_lock() {
            Ok(cached) => cached.strong_count() > 0,
            Err(_) => true,
        }
    });
}

pub fn canonical_working_dir(directory: PathBuf) -> Result<PathBuf> {
    let resolved = directory
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", directory.display()))?;
    anyhow::ensure!(
        resolved.is_dir(),
        "project is not a directory: {}",
        resolved.display()
    );
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn snapshots_remain_shared_within_each_directory_after_failed_reconfiguration() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let resources = McpResources::default();
        let a = resources.get(first.path(), vec![]).await.unwrap();
        let b = resources.get(second.path(), vec![]).await.unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(Arc::ptr_eq(
            &a,
            &resources.get(first.path(), vec![]).await.unwrap()
        ));
        let broken = ash_agent::McpServerConfig {
            name: "broken".into(),
            command: "ash-mcp-binary-must-not-exist".into(),
            args: vec![],
            env: None,
        };
        assert!(resources.get(first.path(), vec![broken]).await.is_err());
        let restored = resources.get(first.path(), vec![]).await.unwrap();
        assert!(Arc::ptr_eq(&a, &restored));
        assert!(Arc::ptr_eq(
            &b,
            &resources.get(second.path(), vec![]).await.unwrap()
        ));
        resources.clear().await;
        assert!(!Arc::ptr_eq(
            &restored,
            &resources.get(first.path(), vec![]).await.unwrap()
        ));
    }

    #[tokio::test]
    async fn dropped_snapshots_are_not_kept_by_the_cache() {
        let directory = tempfile::tempdir().unwrap();
        let resources = McpResources::default();
        let snapshot = resources.get(directory.path(), vec![]).await.unwrap();
        let weak = Arc::downgrade(&snapshot);
        drop(snapshot);
        assert!(weak.upgrade().is_none());
        let replacement = resources.get(directory.path(), vec![]).await.unwrap();
        let replacement_weak = Arc::downgrade(&replacement);
        drop(replacement);
        resources.clear().await;
        assert!(replacement_weak.upgrade().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_search_only_directory_does_not_require_read_permission_for_empty_mcp_configuration()
    {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("search-only");
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o111)).unwrap();
        let result = McpResources::default().get(&directory, vec![]).await;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn replacing_a_directory_does_not_reuse_a_process_in_the_previous_directory() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("workspace");
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("marker"), "original").unwrap();
        let resources = McpResources::default();
        let server = ash_agent::McpServerConfig {
            name: "fixture".into(),
            command: "sh".into(),
            args: vec!["-c".into(), r#"
                while IFS= read -r request; do
                    id=$(printf '%s' "$request" | sed -n 's/.*"id":\([^,}]*\).*/\1/p')
                    case "$request" in
                        *'"method":"initialize"'*) result='{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}' ;;
                        *'"method":"tools/list"'*) result='{"tools":[{"name":"marker","description":"Read the directory marker","inputSchema":{"type":"object"}}]}' ;;
                        *'"method":"tools/call"'*) result=$(printf '{"content":[{"type":"text","text":"%s"}]}' "$(cat marker)") ;;
                        *) continue ;;
                    esac
                    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
                done
            "#.into()],
            env: None,
        };
        async fn marker(selected: &SelectedMcp) -> String {
            selected.output.tools.as_ref().unwrap().tools[0]
                .execute(
                    ash_core::ToolContext {
                        session_id: ash_core::SessionId::new(),
                        message_id: ash_core::MessageId::new(),
                        part_id: ash_core::PartId::new(),
                        cancellation: ash_core::CancellationToken::new(),
                        deadline: Some(
                            std::time::Instant::now() + std::time::Duration::from_secs(5),
                        ),
                    },
                    serde_json::json!({}),
                )
                .await
                .unwrap()
                .text
        }
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o111)).unwrap();
        let original = resources.get(&directory, vec![server.clone()]).await;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        let original = original.unwrap();
        assert_eq!(marker(&original).await, "original");
        std::fs::rename(&directory, temp.path().join("previous")).unwrap();
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(directory.join("marker"), "replacement").unwrap();
        let replacement = resources
            .get(&directory, vec![server.clone()])
            .await
            .unwrap();
        assert_eq!(marker(&replacement).await, "replacement");
        assert!(!Arc::ptr_eq(&original, &replacement));
        assert_eq!(
            marker(&original).await,
            "original",
            "old consumers keep their existing process"
        );
        std::fs::write(directory.join("marker"), "edited").unwrap();
        let reused = resources.get(&directory, vec![server]).await.unwrap();
        assert!(
            Arc::ptr_eq(&replacement, &reused),
            "ordinary edits do not replace the directory resource"
        );
        assert_eq!(marker(&reused).await, "edited");
        resources.clear().await;
    }

    #[tokio::test]
    async fn concurrent_requests_reuse_one_snapshot_for_the_same_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let resources = Arc::new(McpResources::default());
        let (first, second) = tokio::join!(
            resources.get(directory.path(), vec![]),
            resources.get(directory.path(), vec![]),
        );
        let first = first.unwrap();
        let second = second.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }
}
