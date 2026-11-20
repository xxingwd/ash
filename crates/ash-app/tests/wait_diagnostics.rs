//! Public collaboration waits are diagnostics, not durable scheduling state.
use ash_app::{App, AppConfig, CreateAgent, Harness, Models, OperationId, WaitAgents, WaitReason};
use ash_core::{
    AshError, CancellationToken, ItemId, ModelClient, ModelRequest, ModelStream, ProtocolError,
    SessionId,
};
use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

const PRIVATE: &str = "wait-private-sentinel";

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);
impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
    async fn wait_for_count(&self, needle: &str, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.text().matches(needle).count() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

struct Model {
    started: Notify,
}
impl ModelClient for Model {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let (input, _) = request.context.current().unwrap();
        assert!(input.text().contains("hold"));
        self.started.notify_one();
        Ok(Box::pin(futures::stream::pending()))
    }
}

#[tokio::test]
async fn host_wait_logs_correlate_observed_results_without_payloads() {
    let logs = Logs::default();
    let writer = logs.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let model = Arc::new(Model {
        started: Notify::new(),
    });
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": {"fixture": {"models": {"model": {"protocol": "openai", "context_window": 200000}}}}
    })).unwrap()).unwrap().with_client("fixture/model", model.clone()).unwrap();
    let app = Arc::new(
        App::open_with_harness(
            AppConfig {
                data_dir: directory.path().join("data"),
                ..Default::default()
            },
            Arc::new(models),
            Harness::custom(Vec::new(), Vec::new()),
        )
        .await
        .unwrap(),
    );
    let project = app
        .create_project(directory.path().into(), None)
        .await
        .unwrap();
    let owner = SessionId::new();
    app.create_session(owner, project.id, None, None)
        .await
        .unwrap();
    let branch = app.session(owner).await.unwrap().session.selected_branch_id;
    let source = ItemId::new();
    app.inject(branch, source, PRIVATE.into(), None)
        .await
        .unwrap();
    let host = app.collaboration(owner, source).await.unwrap();
    let empty = WaitAgents {
        agent_ids: Some(vec![]),
        timeout: Some(1),
    };
    assert_eq!(
        host.wait(empty, CancellationToken::new())
            .await
            .unwrap()
            .reason,
        WaitReason::NoTargets
    );
    let child = host
        .create(
            OperationId::new(),
            CreateAgent {
                name: "waiting-child".into(),
                input: "hold".into(),
                profile: None,
                request_id: None,
            },
        )
        .await
        .unwrap()
        .agent_id;
    let app_for_drain = app.clone();
    let drain = tokio::spawn(async move { app_for_drain.drain(owner).await });
    tokio::time::timeout(Duration::from_secs(5), model.started.notified())
        .await
        .unwrap();
    let request = WaitAgents {
        agent_ids: Some(vec![child]),
        timeout: Some(1),
    };
    assert_eq!(
        host.wait(request.clone(), CancellationToken::new())
            .await
            .unwrap()
            .reason,
        WaitReason::TimedOut
    );

    let cancellation = CancellationToken::new();
    let wait_cancel = cancellation.clone();
    let app_for_wait = app.clone();
    let waiting = tokio::spawn(async move {
        let host = app_for_wait.collaboration(owner, source).await.unwrap();
        host.wait(
            WaitAgents {
                agent_ids: Some(vec![child]),
                timeout: Some(30),
            },
            wait_cancel,
        )
        .await
    });
    logs.wait_for_count("phase=\"host_wait\"", 3).await;
    cancellation.cancel();
    assert!(matches!(waiting.await.unwrap(), Err(AshError::Cancelled)));
    let app_for_wait = app.clone();
    let ready_wait = tokio::spawn(async move {
        let host = app_for_wait.collaboration(owner, source).await.unwrap();
        host.wait(
            WaitAgents {
                agent_ids: Some(vec![child]),
                timeout: Some(30),
            },
            CancellationToken::new(),
        )
        .await
    });
    logs.wait_for_count("phase=\"host_wait\"", 4).await;
    host.interrupt(OperationId::new(), child).await.unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(5), ready_wait)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), drain)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(ready.reason, WaitReason::TargetReady);

    app.shutdown().await.unwrap();
    let text = logs.text();
    assert!(!text.contains(PRIVATE), "sensitive payload logged: {text}");
    for outcome in ["no_targets", "timed_out", "cancelled", "target_ready"] {
        let resolved = text
            .lines()
            .find(|line| {
                line.contains("phase=\"host_wait_resolved\"")
                    && line.contains(&format!("outcome=\"{outcome}\""))
                    && line.contains(&format!("session_id={owner}"))
                    && line.contains(&format!("item_id={source}"))
            })
            .unwrap_or_else(|| panic!("missing host {outcome}: {text}"));
        let wait_id = resolved
            .split_whitespace()
            .find(|field| field.starts_with("wait_id="))
            .unwrap();
        assert!(
            text.lines().any(|line| line.contains("phase=\"host_wait\"")
                && line.split_whitespace().any(|field| field == wait_id)),
            "resolved wait has no matching start: {text}"
        );
    }
}
