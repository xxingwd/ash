use anyhow::{Context, Result};
use ash_core::AshError;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio::sync::{Mutex, OnceCell};

type McpCells = BTreeMap<PathBuf, (String, Arc<OnceCell<Arc<ash_agent::McpManager>>>)>;

#[derive(Default)]
pub(crate) struct McpResources {
    connections: Mutex<McpCells>,
}

impl McpResources {
    pub async fn get(
        &self,
        directory: &std::path::Path,
        servers: Vec<ash_agent::McpServerConfig>,
    ) -> Result<Arc<ash_agent::McpManager>, AshError> {
        // Value canonicalizes object keys, including the server environment.
        let key = serde_json::to_value((directory, &servers))
            .and_then(|value| serde_json::to_string(&value))
            .map_err(|error| AshError::Config(error.to_string()))?;
        let cell = {
            let mut connections = self.connections.lock().await;
            let entry = connections
                .entry(directory.to_path_buf())
                .or_insert_with(|| (key.clone(), Arc::new(OnceCell::new())));
            if entry.0 != key {
                *entry = (key, Arc::new(OnceCell::new()));
            }
            entry.1.clone()
        };
        cell.get_or_try_init(|| async {
            let mut manager = ash_agent::McpManager::new();
            for server in servers {
                manager.connect_in(server, directory).await?;
            }
            Ok(Arc::new(manager))
        })
        .await
        .cloned()
    }

    pub async fn clear(&self) {
        self.connections.lock().await.clear();
    }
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
    async fn connections_remain_shared_across_directories_and_failed_reconfiguration() {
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
        let replacement = resources.get(first.path(), vec![]).await.unwrap();
        assert!(!Arc::ptr_eq(&a, &replacement));
        assert!(Arc::ptr_eq(
            &b,
            &resources.get(second.path(), vec![]).await.unwrap()
        ));
        resources.clear().await;
        assert!(!Arc::ptr_eq(
            &replacement,
            &resources.get(first.path(), vec![]).await.unwrap()
        ));
    }
}
