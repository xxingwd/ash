use anyhow::{Context, Result};
use ash_core::AshError;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Weak},
};
use tokio::sync::Mutex;

type McpSlot = Arc<Mutex<Weak<ash_agent::McpManager>>>;
type McpCells = BTreeMap<String, McpSlot>;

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
            .map_err(|error| AshError::Config(error.into()))?;
        let slot = {
            let mut connections = self.connections.lock().await;
            // Slots only contain weak references. Remove idle slots so paths and
            // server credentials do not accumulate after their manager is gone.
            retain_live(&mut connections);
            connections
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(Weak::new())))
                .clone()
        };
        let mut manager = slot.lock().await;
        if let Some(manager) = manager.upgrade() {
            return Ok(manager);
        }
        let mut created = ash_agent::McpManager::new();
        for server in servers {
            created.connect_in(server, directory).await?;
        }
        let created = Arc::new(created);
        *manager = Arc::downgrade(&created);
        Ok(created)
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
            Ok(manager) => manager.strong_count() > 0,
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
    async fn dropped_managers_are_not_kept_by_the_cache() {
        let directory = tempfile::tempdir().unwrap();
        let resources = McpResources::default();
        let manager = resources.get(directory.path(), vec![]).await.unwrap();
        let weak = Arc::downgrade(&manager);
        drop(manager);
        assert!(weak.upgrade().is_none());
        let replacement = resources.get(directory.path(), vec![]).await.unwrap();
        let replacement_weak = Arc::downgrade(&replacement);
        drop(replacement);
        resources.clear().await;
        assert!(replacement_weak.upgrade().is_none());
    }

    #[tokio::test]
    async fn concurrent_requests_reuse_one_manager_for_the_same_configuration() {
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
