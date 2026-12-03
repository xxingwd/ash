//! SDK-visible capacity limits are admission statistics, not usage or billing.
use ash_agent::{
    engine::{Limits, ModelCallStats, ModelCapacityTimeout, MODEL_CAPACITY_TIMEOUT},
    memory::{self, RunRequest},
    Agent,
};
use ash_core::{
    AshError, CancellationToken, Input, ModelClient, ModelContext, ModelEvent, ModelId,
    ModelRequest, ModelStream, PreparedModelRequest, ProtocolError, StopReason, TurnResult, Usage,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::{Notify, Semaphore};

#[derive(Default)]
struct Model {
    prepared: Notify,
    preparations: AtomicUsize,
    attempts: AtomicUsize,
}
impl ModelClient for Model {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        self.preparations.fetch_add(1, Ordering::SeqCst);
        self.prepared.notify_one();
        Ok(PreparedModelRequest::with_estimate(
            ash_core::RequestEstimate {
                input_tokens: 1,
                output_reserve: None,
                payload_bytes: None,
                version: ash_core::REQUEST_ESTIMATE_VERSION,
            },
            move || self.stream(request.clone()),
        ))
    }
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("admitted".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
fn request(capacity: Arc<Semaphore>) -> RunRequest {
    RunRequest::new(
        ModelContext::default().with_current(Input::user("explicit SDK request"), vec![]),
        CancellationToken::new(),
        Limits {
            models: capacity,
            tools: Arc::new(Semaphore::new(1)),
        },
    )
}

#[tokio::test(start_paused = true)]
async fn capacity_timeout_is_visible_in_final_statistics_and_does_not_steal_the_next_runs_permit() {
    let capacity = Arc::new(Semaphore::new(1));
    let held = capacity.acquire().await.unwrap();
    let model = Arc::new(Model::default());
    let (mut first, observer) = memory::run(
        model.clone(),
        Agent::new(ModelId::new("fixture"), vec![]),
        request(capacity.clone()),
    )
    .unwrap();
    // A slow reader retains only a snapshot. It owns neither permits nor a
    // confirmation receiver, so keeping it alive cannot prevent final reports.
    let snapshot = observer.snapshot();
    model.prepared.notified().await;
    tokio::time::advance(MODEL_CAPACITY_TIMEOUT).await;
    let failed = first.wait().await.unwrap();
    assert!(
        matches!(failed.error, Some(AshError::Config(error)) if error.downcast_ref::<ModelCapacityTimeout>().is_some())
    );
    assert_eq!(
        failed.stats,
        ModelCallStats {
            preparations: 1,
            capacity_requests: 1,
            capacity_wait_ms: 120_000,
            capacity_timeouts: 1,
            ..Default::default()
        }
    );
    assert_eq!(failed.outcome.usage, Usage::default());
    assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
    assert!(snapshot.temporary.is_empty());
    assert!(observer.snapshot().temporary.is_empty());
    drop(held);
    assert_eq!(capacity.available_permits(), 1);
    let (mut second, observer) = memory::run(
        model.clone(),
        Agent::new(ModelId::new("fixture"), vec![]),
        request(capacity.clone()),
    )
    .unwrap();
    drop(observer);
    let success = second.wait().await.unwrap();
    assert!(success.error.is_none(), "{:?}", success.error);
    assert_eq!(
        success.outcome.result,
        TurnResult::Stopped(StopReason::EndTurn)
    );
    assert_eq!(
        success.stats,
        ModelCallStats {
            preparations: 1,
            attempts: 1,
            capacity_requests: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        success.outcome.usage,
        Usage::default(),
        "admission statistics never infer provider usage"
    );
    assert_eq!(model.preparations.load(Ordering::SeqCst), 2);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(capacity.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_an_sdk_capacity_wait_reports_elapsed_wait_without_starting_the_adapter() {
    let capacity = Arc::new(Semaphore::new(0));
    let model = Arc::new(Model::default());
    let (mut handle, observer) = memory::run(
        model.clone(),
        Agent::new(ModelId::new("fixture"), vec![]),
        request(capacity.clone()),
    )
    .unwrap();
    drop(observer);
    model.prepared.notified().await;
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    handle.cancel();
    let result = handle.wait().await.unwrap();
    assert!(matches!(result.error, Some(AshError::Cancelled)));
    assert_eq!(
        result.stats,
        ModelCallStats {
            preparations: 1,
            capacity_requests: 1,
            capacity_wait_ms: 2_000,
            ..Default::default()
        }
    );
    assert_eq!(result.outcome.usage, Usage::default());
    assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
    capacity.add_permits(1);
    assert_eq!(capacity.available_permits(), 1);
}
