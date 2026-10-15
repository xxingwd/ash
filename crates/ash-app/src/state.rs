use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use crate::persistence::replace_file;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Shared runtime preferences. Provider configuration remains in model.yaml.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct AppState {
    pub model: Option<String>,
    pub recent_models: Vec<String>,
}

impl AppState {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("state.json");
        if let Some(bytes) = read_optional(&path)? {
            return serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes)
                .and_then(|fields| serde_json::from_value(serde_json::Value::Object(fields)))
                .with_context(|| format!("invalid application state: {}", path.display()));
        }
        Ok(Self::default())
    }

    fn remember(mut self, model: String) -> Self {
        self.recent_models.retain(|id| id != &model);
        self.recent_models.insert(0, model.clone());
        self.recent_models.truncate(10);
        self.model = Some(model);
        self
    }
}

pub(crate) struct StateStore {
    values: RwLock<Arc<AppState>>,
    directory: Option<PathBuf>,
}

impl StateStore {
    /// Embedded runtimes use in-memory preferences when no directory is supplied.
    pub fn new(state: AppState, directory: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            values: RwLock::new(Arc::new(state)),
            directory,
        })
    }

    pub fn snapshot(&self) -> Arc<AppState> {
        self.values
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// App serializes updates and owns accepted operations through completion.
    pub async fn remember(self: &Arc<Self>, model: String) -> Result<()> {
        let store = self.clone();
        // The worker publishes disk and memory even if its awaiting future is dropped.
        tokio::task::spawn_blocking(move || -> Result<()> {
            let state = Arc::new(store.snapshot().as_ref().clone().remember(model));
            *store
                .values
                .write()
                .unwrap_or_else(|error| error.into_inner()) = state.clone();
            // A save failure retains the live selection; the caller reports the warning.
            if let Some(directory) = &store.directory {
                save(directory, &state)?;
            }
            Ok(())
        })
        .await?
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn save(directory: &Path, state: &AppState) -> Result<()> {
    let path = directory.join("state.json");
    (|| -> Result<()> {
        replace_file(&path, &serde_json::to_vec_pretty(state)?)?;
        std::fs::File::open(directory)?.sync_all()?;
        Ok(())
    })()
    .with_context(|| format!("cannot save {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_files_use_empty_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::load(directory.path()).unwrap();
        assert!(state.model.is_none() && state.recent_models.is_empty());
    }

    #[tokio::test]
    async fn state_file_remembers_selection_and_recent_models() {
        let directory = tempfile::tempdir().unwrap();
        let store = StateStore::new(AppState::default(), Some(directory.path().into()));
        store.remember("b/m".into()).await.unwrap();
        store.remember("a/m".into()).await.unwrap();
        let saved = AppState::load(directory.path()).unwrap();
        insta::assert_json_snapshot!(saved, @r#"
        {
          "model": "a/m",
          "recent_models": [
            "a/m",
            "b/m"
          ]
        }
        "#);
        assert!(directory.path().join("state.json").is_file());
        assert!(!directory.path().join("model.json").exists());
    }

    #[test]
    fn state_file_is_independent_of_model_json() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("model.json"), "invalid legacy data").unwrap();
        std::fs::write(directory.path().join("state.json"), r#"{"model":"a/m"}"#).unwrap();
        let state = AppState::load(directory.path()).unwrap();
        assert_eq!(state.model.as_deref(), Some("a/m"));
        assert!(state.recent_models.is_empty());
    }

    #[test]
    fn invalid_state_is_reported_without_overwriting_files() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("model.json"), r#"["a/m"]"#).unwrap();
        let path = directory.path().join("state.json");
        for data in [
            "not-json",
            "",
            "[]",
            r#"{"model":1}"#,
            r#"{"recent_models":[1]}"#,
            r#"{"unknown":true}"#,
        ] {
            std::fs::write(&path, data).unwrap();
            assert!(AppState::load(directory.path()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), data);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(AppState::load(directory.path()).is_err());
    }

    #[test]
    fn empty_state_does_not_import_legacy_preferences() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("model.json"), r#"["a/m"]"#).unwrap();
        std::fs::write(directory.path().join("state.json"), "{}").unwrap();
        let state = AppState::load(directory.path()).unwrap();
        assert!(state.model.is_none() && state.recent_models.is_empty());
    }

    #[test]
    fn missing_state_does_not_read_model_json() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("model.json");
        for contents in [
            r#"["b/m", "a/m"]"#,
            "not-json",
            "",
            "{}",
            r#""a/m""#,
            r#"["a/m",1]"#,
        ] {
            std::fs::write(&path, contents).unwrap();
            let state = AppState::load(directory.path()).unwrap();
            assert!(state.model.is_none() && state.recent_models.is_empty());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
            assert!(!directory.path().join("state.json").exists());
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let state = AppState::load(directory.path()).unwrap();
        assert!(state.model.is_none() && state.recent_models.is_empty());
    }

    #[test]
    fn recent_models_are_unique_and_bounded() {
        let state = (0..12).fold(AppState::default(), |state, index| {
            state.remember(format!("p/{index}"))
        });
        let state = state.remember("p/5".into());
        assert_eq!(state.model.as_deref(), Some("p/5"));
        assert_eq!(
            state.recent_models,
            ["p/5", "p/11", "p/10", "p/9", "p/8", "p/7", "p/6", "p/4", "p/3", "p/2"]
        );
    }

    #[tokio::test]
    async fn save_failure_preserves_the_live_selection_and_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let store = StateStore::new(AppState::default(), Some(directory.path().into()));
        store.remember("a/m".into()).await.unwrap();
        let path = directory.path().join("state.json");
        std::fs::rename(&path, directory.path().join("previous.json")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.remember("b/m".into()).await.is_err());
        assert_eq!(store.snapshot().model.as_deref(), Some("b/m"));
        let saved: AppState =
            serde_json::from_slice(&std::fs::read(directory.path().join("previous.json")).unwrap())
                .unwrap();
        assert_eq!(saved.model.as_deref(), Some("a/m"));
        assert!(path.is_dir());
    }

    #[test]
    fn cancelled_save_finishes_disk_and_memory_publication() {
        use futures::FutureExt;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let store = StateStore::new(AppState::default(), Some(directory.path().into()));
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
            started_rx.await.unwrap();

            let pending = store.remember("a/m".into()).now_or_never().is_none();
            release_tx.send(()).unwrap();
            blocker.await.unwrap();
            // The only worker runs this barrier after the detached save.
            tokio::task::spawn_blocking(|| {}).await.unwrap();

            assert!(pending);
            let saved = AppState::load(directory.path()).unwrap();
            assert_eq!(saved.model, store.snapshot().model);
            assert_eq!(saved.recent_models, ["a/m"]);
        });
    }
}
