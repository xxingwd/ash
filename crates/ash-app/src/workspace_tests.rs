use super::*;
use crate::session::{HistoryCut, HistoryDirection, HistoryItem};
use ash_core::{
    ContextUpdate, InputMode, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError,
    StopReason,
};
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const OLD: &str = "FIRST_PROJECT_RULE";
const NEW: &str = "SECOND_PROJECT_RULE";

struct WorkspaceModel(AtomicUsize);

impl ModelClient for WorkspaceModel {
    fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        let call = self.0.fetch_add(1, Ordering::Relaxed);
        let updates = request.context.context_updates();
        let versions = updates
            .iter()
            .filter_map(|record| match &record.update {
                ContextUpdate::Instructions { files } => {
                    assert!(files.iter().all(|file| file.path.ends_with("/AGENTS.md")));
                    Some(files.first().map(|file| file.body.as_str()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        match call {
            0 | 1 => assert_eq!(versions, [Some(OLD)]),
            2 => assert_eq!(versions, [Some(OLD), Some(NEW)]),
            3 => assert_eq!(versions, [Some(OLD), Some(NEW), None]),
            _ => panic!("unexpected model call"),
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("fixture answer".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::test]
async fn workspace_instructions_freeze_refresh_and_revoke_without_public_content() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/flat-context-fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    let directory = tempfile::tempdir_in(fixtures).unwrap();
    let path = directory.path().join("AGENTS.md");
    let model = Arc::new(WorkspaceModel(AtomicUsize::new(0)));
    let (app, _) = App::workspace_instructions_fixture(model.clone())
        .await
        .unwrap();
    let project = app
        .create_project(directory.path().to_path_buf(), None)
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project.id, None)
        .await
        .unwrap();
    for (index, update) in [Some(OLD), Some(OLD), Some(NEW), None]
        .into_iter()
        .enumerate()
    {
        match update {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        app.send(
            scope.branch_id,
            ItemId::new(),
            Input::user("observe project rules"),
            InputMode::Followup,
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), app.drain(scope.session_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(model.0.load(Ordering::Relaxed), index + 1);
    }
    let page = app
        .history(
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 20,
            },
        )
        .await
        .unwrap();
    let contexts = page
        .items
        .iter()
        .filter_map(|item| match item {
            HistoryItem::Context(item) => Some(item),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(contexts.len(), 3);
    assert!(!format!("{page:?}").contains("PROJECT_RULE"));
    assert!(!format!("{page:?}").contains("AGENTS.md"));
    assert!(app
        .item_detail(scope, contexts[0].id)
        .await
        .unwrap()
        .is_none());
    app.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_instructions_reject_linked_file() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/flat-context-fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    let directory = tempfile::tempdir_in(fixtures).unwrap();
    let other = directory.path().join("other.md");
    std::fs::write(&other, OLD).unwrap();
    std::os::unix::fs::symlink(&other, directory.path().join("AGENTS.md")).unwrap();
    assert!(
        ash_agent::Instructions::workspace(directory.path().to_path_buf())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn oversized_workspace_instructions_fail_one_execution_and_runtime_dispatches_next() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/flat-context-fixtures");
    std::fs::create_dir_all(&fixtures).unwrap();
    let directory = tempfile::tempdir_in(fixtures).unwrap();
    let path = directory.path().join("AGENTS.md");
    let model = Arc::new(WorkspaceModel(AtomicUsize::new(0)));
    let (app, _) = App::workspace_instructions_fixture(model.clone())
        .await
        .unwrap();
    let project = app
        .create_project(directory.path().to_path_buf(), None)
        .await
        .unwrap();
    let scope = app
        .create_session(SessionId::new(), project.id, None)
        .await
        .unwrap();

    std::fs::write(
        &path,
        "x".repeat(crate::execution::MAX_WORKSPACE_INSTRUCTION_BODY_BYTES + 1),
    )
    .unwrap();
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user("oversized project instructions"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), app.drain(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.0.load(Ordering::Relaxed), 0);
    assert_eq!(
        app.watch_session(scope)
            .await
            .unwrap()
            .snapshot()
            .baseline
            .last_result,
        Some(crate::session_publication::ExecutionResult::Failed(
            crate::session_publication::ErrorInfo::ExecutionFailed,
        )),
    );

    std::fs::write(&path, OLD).unwrap();
    app.send(
        scope.branch_id,
        ItemId::new(),
        Input::user("retry with valid project instructions"),
        InputMode::Followup,
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), app.drain(scope.session_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(model.0.load(Ordering::Relaxed), 1);
    app.shutdown().await.unwrap();
}
