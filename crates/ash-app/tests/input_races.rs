use ash_app::{App, AppConfig, Models};
use ash_core::{ItemId, ModelClient, ModelRequest, ModelStream, ProtocolError, SessionId};
use std::sync::Arc;
async fn open(data: &std::path::Path, model: Arc<dyn ModelClient>) -> App {
    let models=Models::from_config(serde_json::from_value(serde_json::json!({"providers":{"test":{"models":{"model":{"protocol":"openai","context_window":200000}}}}})).unwrap()).unwrap().with_client("test/model",model).unwrap();
    App::open(
        AppConfig {
            data_dir: data.into(),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await
    .unwrap()
}
use ash_core::InputMode;
use tokio::sync::Notify;
struct Held(Notify);
impl ModelClient for Held {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.0.notify_one();
        Ok(Box::pin(futures::stream::pending()))
    }
}
#[tokio::test]
async fn withdrawal_and_stop_fence_promotion_on_the_exact_execution() {
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Held(Notify::new()));
    let app = open(&dir.path().join("data"), model.clone()).await;
    let host = &app;
    let project = app.create_project(dir.path().into(), None).await.unwrap();
    let id = SessionId::new();
    let scope = host.create_session(id, project.id, None).await.unwrap();
    let send = |item| host.send(scope.branch_id, item, "message".into(), InputMode::Followup);
    send(ItemId::new()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), model.0.notified())
        .await
        .unwrap();
    let execution = host
        .watch_session(scope)
        .await
        .unwrap()
        .snapshot()
        .baseline
        .execution_id
        .unwrap();
    let first = ItemId::new();
    send(first).await.unwrap();
    assert!(host
        .promote(
            scope.branch_id,
            first,
            ash_app::session_publication::ExecutionId(uuid::Uuid::new_v4())
        )
        .await
        .is_err());
    assert_eq!(
        host.withdraw(id, first).await.unwrap().1,
        InputMode::Followup
    );
    assert!(host
        .promote(scope.branch_id, first, execution)
        .await
        .is_err());
    let second = ItemId::new();
    send(second).await.unwrap();
    for _ in 0..2 {
        host.promote(scope.branch_id, second, execution)
            .await
            .unwrap();
    }
    send(second).await.unwrap();
    app.stop(id).await.unwrap();
    assert!(host
        .promote(scope.branch_id, second, execution)
        .await
        .is_err());
    let open = host.watch_session(scope).await.unwrap();
    let state = &open.snapshot().baseline;
    assert!(state.queue.paused);
    assert_eq!(state.queue.total, 1);
    assert!(state.execution_id.is_none());
    app.shutdown().await.unwrap();
}
