use super::*;

#[derive(Default)]
struct ImmediateFailure {
    preparations: AtomicUsize,
    attempts: AtomicUsize,
}

impl ModelClient for ImmediateFailure {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        self.preparations.fetch_add(1, Ordering::SeqCst);
        Ok(PreparedModelRequest::with_estimate(
            test_estimate(1),
            move || self.stream(request.clone()),
        ))
    }

    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Err(ProtocolError::Request(
            "adapter failed before returning a stream".into(),
        ))
    }
}

#[tokio::test]
async fn immediate_adapter_failure_consumes_the_last_attempt_without_claiming_usage() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let mut attempts_left = 1;
    let response = runner
        .call_limited(prepared, false, &mut attempts_left)
        .await
        .unwrap();
    assert!(matches!(response, ModelResponse::Failed {
        error: AshError::Protocol(ProtocolError::Request(error)), ..
    } if error == "adapter failed before returning a stream"));
    assert_eq!(attempts_left, 0);
    assert_eq!(model.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(runner.stats.attempts, 1);
    assert_eq!(runner.stats.capacity_requests, 1);
    assert_eq!(runner.stats.capacity_timeouts, 0);
    assert_eq!(runner.limits.models.available_permits(), 1);
    assert_eq!(runner.usage, Usage::default());
}

#[tokio::test]
async fn retry_backoff_releases_the_model_permit_and_cancellation_starts_no_extra_attempt() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    let models = runner.limits.models.clone();
    let cancellation = runner.cancellation.clone();
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let mut attempts_left = 2;
    {
        let call = runner.call_limited(prepared, false, &mut attempts_left);
        tokio::pin!(call);
        // The adapter fails synchronously. Its first suspension is retry backoff,
        // so no wall-clock delay is needed to inspect the released permit.
        assert!(futures::poll!(&mut call).is_pending());
        assert_eq!(model.attempts.load(Ordering::SeqCst), 1);
        let permit = models
            .try_acquire()
            .expect("retry delay must not hold model capacity");
        cancellation.cancel();
        assert!(matches!(call.await, Err(AshError::Cancelled)));
        drop(permit);
    }
    assert_eq!(attempts_left, 1);
    assert_eq!(model.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(models.available_permits(), 1);
    assert_eq!(runner.usage, Usage::default());
}

#[tokio::test(start_paused = true)]
async fn cancellation_while_waiting_for_model_capacity_does_not_consume_an_attempt() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    let models = runner.limits.models.clone();
    let held = models.acquire().await.unwrap();
    let cancellation = runner.cancellation.clone();
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let mut attempts_left = 2;
    {
        let call = runner.call_limited(prepared, false, &mut attempts_left);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending());
        assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
        tokio::time::advance(Duration::from_secs(2)).await;
        cancellation.cancel();
        assert!(matches!(call.await, Err(AshError::Cancelled)));
    }
    assert_eq!(attempts_left, 2);
    assert_eq!(runner.stats.capacity_requests, 1);
    assert_eq!(runner.stats.capacity_wait_ms, 2_000);
    assert_eq!(runner.stats.capacity_timeouts, 0);
    assert_eq!(runner.stats.attempts, 0);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
    drop(held);
    assert_eq!(models.available_permits(), 1);
}

#[tokio::test]
async fn preparation_token_and_encoded_payload_failures_never_start_the_adapter() {
    #[derive(Clone, Copy)]
    enum Rejection {
        Preparation,
        InputBudget,
        EncodedPayload,
    }
    struct Rejected {
        rejection: Rejection,
        preparations: AtomicUsize,
        attempts: AtomicUsize,
    }
    impl ModelClient for Rejected {
        fn prepare(&self, _: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
            self.preparations.fetch_add(1, Ordering::SeqCst);
            if matches!(self.rejection, Rejection::Preparation) {
                return Err(ProtocolError::Request("request preparation failed".into()));
            }
            Ok(PreparedModelRequest::with_estimate(
                RequestEstimate {
                    input_tokens: if matches!(self.rejection, Rejection::InputBudget) {
                        101
                    } else {
                        1
                    },
                    payload_bytes: matches!(self.rejection, Rejection::EncodedPayload)
                        .then_some(MAX_OUTPUT_BYTES + 1),
                    output_reserve: None,
                    version: ash_core::REQUEST_ESTIMATE_VERSION,
                },
                || {
                    self.attempts.fetch_add(1, Ordering::SeqCst);
                    panic!("a rejected request must not start the adapter")
                },
            ))
        }
        fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
            panic!("the prepared adapter owns its stream")
        }
    }
    for rejection in [
        Rejection::Preparation,
        Rejection::InputBudget,
        Rejection::EncodedPayload,
    ] {
        let model = Rejected {
            rejection,
            preparations: AtomicUsize::new(0),
            attempts: AtomicUsize::new(0),
        };
        let (mut runner, _receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100),
            ModelContext::default()
                .with_baseline(vec![], String::new())
                .with_current(Input::user("task"), vec![]),
        );
        let result = tokio::time::timeout(Duration::from_secs(1), runner.run_loop())
            .await
            .unwrap();
        match rejection {
            Rejection::Preparation => assert!(
                matches!(result, Err(AshError::Protocol(ProtocolError::Request(error))) if error == "request preparation failed")
            ),
            Rejection::InputBudget => assert!(
                matches!(result, Err(AshError::Config(error)) if error.downcast_ref::<compaction::CompactionError>() == Some(&compaction::CompactionError::InputLimit { tokens: 101, budget: 100 }))
            ),
            Rejection::EncodedPayload => assert!(matches!(
                result,
                Err(AshError::App(AppError::PayloadTooLarge))
            )),
        }
        assert_eq!(runner.stats.preparations, 1);
        assert_eq!(
            runner.stats.preparation_failures,
            u64::from(matches!(rejection, Rejection::Preparation))
        );
        assert_eq!(
            runner.stats.request_rejections,
            u64::from(!matches!(rejection, Rejection::Preparation))
        );
        assert_eq!(runner.stats.attempts, 0);
        assert_eq!(runner.stats.capacity_requests, 0);
        assert_eq!(runner.stats.capacity_wait_ms, 0);
        assert_eq!(runner.stats.capacity_timeouts, 0);
        assert_eq!(model.preparations.load(Ordering::SeqCst), 1);
        assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
        assert_eq!(runner.limits.models.available_permits(), 1);
        assert_eq!(runner.limits.tools.available_permits(), 1);
        assert_eq!(runner.usage, Usage::default());
    }
}

#[tokio::test(start_paused = true)]
async fn capacity_timeout_is_typed_and_preserves_attempt_budget_and_usage() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    let models = runner.limits.models.clone();
    let held = models.acquire().await.unwrap();
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let mut attempts_left = 2;
    {
        let call = runner.call_limited(prepared, false, &mut attempts_left);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending());
        tokio::time::advance(MODEL_CAPACITY_TIMEOUT).await;
        assert!(
            matches!(call.await, Err(AshError::Config(error)) if error.downcast_ref::<ModelCapacityTimeout>().is_some())
        );
    }
    assert_eq!(attempts_left, 2);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
    assert_eq!(runner.stats.capacity_requests, 1);
    assert_eq!(runner.stats.capacity_wait_ms, 120_000);
    assert_eq!(runner.stats.capacity_timeouts, 1);
    assert_eq!(runner.stats.attempts, 0);
    assert_eq!(runner.usage, Usage::default());
    drop(held);
    assert_eq!(models.available_permits(), 1);
}

#[tokio::test(start_paused = true)]
async fn ready_cancellation_wins_over_available_capacity_and_an_expired_wait() {
    for expired in [false, true] {
        let model = ImmediateFailure::default();
        let (mut runner, _receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            ModelContext::default(),
        );
        let models = runner.limits.models.clone();
        let cancellation = runner.cancellation.clone();
        let prepared = model
            .prepare(runner.request(runner.state.context.clone()))
            .unwrap();
        let mut attempts_left = 1;
        if expired {
            let held = models.acquire().await.unwrap();
            {
                let call = runner.call_limited(prepared, false, &mut attempts_left);
                tokio::pin!(call);
                assert!(futures::poll!(&mut call).is_pending());
                // advance does not poll this local future: all three branches are
                // ready together when it is next polled, so cancellation must win.
                tokio::time::advance(MODEL_CAPACITY_TIMEOUT).await;
                cancellation.cancel();
                drop(held);
                assert!(matches!(call.await, Err(AshError::Cancelled)));
            }
        } else {
            cancellation.cancel();
            assert!(matches!(
                runner
                    .call_limited(prepared, false, &mut attempts_left)
                    .await,
                Err(AshError::Cancelled)
            ));
        }
        assert_eq!(attempts_left, 1);
        assert_eq!(runner.stats.attempts, 0);
        assert_eq!(runner.stats.capacity_timeouts, 0);
        assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
        assert_eq!(models.available_permits(), 1);
        assert_eq!(runner.usage, Usage::default());
    }
}

#[tokio::test(start_paused = true)]
async fn closed_capacity_is_storage_unavailable_not_a_timeout_or_adapter_attempt() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    runner.limits.models.close();
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let mut attempts_left = 1;
    assert!(matches!(
        runner
            .call_limited(prepared, false, &mut attempts_left)
            .await,
        Err(AshError::App(AppError::StorageUnavailable))
    ));
    assert_eq!(attempts_left, 1);
    assert_eq!(runner.stats.capacity_requests, 1);
    assert_eq!(runner.stats.capacity_wait_ms, 0);
    assert_eq!(runner.stats.capacity_timeouts, 0);
    assert_eq!(runner.stats.attempts, 0);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn capacity_available_before_deadline_starts_once_and_releases_its_permit() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    let models = runner.limits.models.clone();
    let held = models.acquire().await.unwrap();
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let mut attempts_left = 1;
    {
        let call = runner.call_limited(prepared, false, &mut attempts_left);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending());
        tokio::time::advance(MODEL_CAPACITY_TIMEOUT - Duration::from_millis(1)).await;
        drop(held);
        assert!(matches!(call.await.unwrap(), ModelResponse::Failed { .. }));
    }
    assert_eq!(attempts_left, 0);
    assert_eq!(runner.stats.capacity_requests, 1);
    assert_eq!(runner.stats.capacity_wait_ms, 119_999);
    assert_eq!(runner.stats.capacity_timeouts, 0);
    assert_eq!(runner.stats.attempts, 1);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(models.available_permits(), 1);
    assert_eq!(runner.usage, Usage::default());
}

#[tokio::test(start_paused = true)]
async fn retry_attempts_have_independent_capacity_deadlines_and_exclude_backoff_from_wait_time() {
    let model = ImmediateFailure::default();
    let (mut runner, _receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]),
        ModelContext::default(),
    );
    let models = runner.limits.models.clone();
    let prepared = model
        .prepare(runner.request(runner.state.context.clone()))
        .unwrap();
    let first_permit = models.acquire().await.unwrap();
    let near_deadline = MODEL_CAPACITY_TIMEOUT - Duration::from_millis(1);
    let mut attempts_left = 2;
    {
        let call = runner.call_limited(prepared, false, &mut attempts_left);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending());
        tokio::time::advance(near_deadline).await;
        drop(first_permit);
        assert!(futures::poll!(&mut call).is_pending());
        assert_eq!(model.attempts.load(Ordering::SeqCst), 1);
        let second_permit = models
            .try_acquire()
            .expect("retry backoff releases capacity");
        tokio::time::advance(retry_delay(0)).await;
        assert!(futures::poll!(&mut call).is_pending());
        // Total run time now exceeds two minutes, but this independent wait has
        // its own full deadline rather than borrowing the first wait's budget.
        tokio::time::advance(near_deadline).await;
        drop(second_permit);
        assert!(matches!(call.await.unwrap(), ModelResponse::Failed { .. }));
    }
    assert_eq!(attempts_left, 0);
    assert_eq!(runner.stats.attempts, 2);
    assert_eq!(runner.stats.capacity_requests, 2);
    assert_eq!(runner.stats.capacity_wait_ms, 239_998);
    assert_eq!(runner.stats.capacity_timeouts, 0);
    assert_eq!(model.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(models.available_permits(), 1);
    assert_eq!(runner.usage, Usage::default());
}

#[tokio::test(start_paused = true)]
async fn exhausted_attempts_and_invalid_payload_are_rejected_before_blocked_capacity() {
    for invalid_payload in [false, true] {
        let model = ImmediateFailure::default();
        let (mut runner, _receiver) = confirmation_runner(
            &model,
            Agent::new(ash_core::ModelId::new("test"), vec![]),
            ModelContext::default(),
        );
        let models = runner.limits.models.clone();
        let _held = models.acquire().await.unwrap();
        let prepared = PreparedModelRequest::with_estimate(
            RequestEstimate {
                input_tokens: 1,
                payload_bytes: invalid_payload.then_some(MAX_OUTPUT_BYTES + 1),
                output_reserve: None,
                version: ash_core::REQUEST_ESTIMATE_VERSION,
            },
            || panic!("pre-admission rejection must never invoke the adapter"),
        );
        let mut attempts_left = usize::from(invalid_payload);
        {
            let call = runner.call_limited(prepared, false, &mut attempts_left);
            tokio::pin!(call);
            let std::task::Poll::Ready(result) = futures::poll!(&mut call) else {
                panic!("invalid requests must not wait for model capacity");
            };
            if invalid_payload {
                assert!(matches!(
                    result,
                    Err(AshError::App(AppError::PayloadTooLarge))
                ));
            } else {
                assert!(
                    matches!(result, Err(AshError::Config(error)) if error.downcast_ref::<ModelAttemptsExhausted>().is_some())
                );
            }
        }
        assert_eq!(attempts_left, usize::from(invalid_payload));
        assert_eq!(runner.stats.request_rejections, u64::from(invalid_payload));
        assert_eq!(runner.stats.capacity_requests, 0);
        assert_eq!(runner.stats.capacity_wait_ms, 0);
        assert_eq!(runner.stats.capacity_timeouts, 0);
        assert_eq!(runner.stats.attempts, 0);
        assert_eq!(runner.usage, Usage::default());
    }
}
