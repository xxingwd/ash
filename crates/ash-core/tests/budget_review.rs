use std::sync::Arc;

use ash_core::{
    BudgetCheckpoint, Input, ModelContext, ModelId, ModelItem, ModelRequest, Part, PartBody,
    RequestEstimate, RequestScope, REQUEST_ESTIMATE_VERSION,
};

fn request(items: Vec<ModelItem>) -> ModelRequest {
    ModelRequest {
        model: ModelId::new("model"),
        session_id: None,
        system: Some("frozen system".into()),
        context: ModelContext::default().with_current(
            Input::user("question"),
            items.into_iter().map(Arc::new).collect(),
        ),
        tools: vec![],
        max_tokens: None,
    }
}

fn estimate(input_tokens: usize) -> RequestEstimate {
    RequestEstimate {
        input_tokens,
        output_reserve: None,
        payload_bytes: None,
        version: REQUEST_ESTIMATE_VERSION,
    }
}

fn checkpoint(request: &ModelRequest) -> BudgetCheckpoint {
    BudgetCheckpoint {
        version: REQUEST_ESTIMATE_VERSION,
        scope: RequestScope::capture(request.view(), "route", Some("protocol/config")),
        estimated_input: ash_core::estimate_request_tokens(request.view()),
        observed_input: 150,
    }
}

#[test]
fn changing_existing_response_boundaries_invalidates_the_measured_prefix() {
    let original = request(vec![
        ModelItem::Text("first answer".into()),
        ModelItem::ResponseEnd,
        ModelItem::Text("second answer".into()),
    ]);
    let checkpoint = checkpoint(&original);
    let changed = request(vec![
        ModelItem::Text("first answer".into()),
        ModelItem::Text("second answer".into()),
        ModelItem::Input(Arc::new(Input::user("additional input".repeat(100)))),
    ]);
    assert_eq!(
        checkpoint.calibrated_tokens(
            changed.view(),
            "route",
            Some("protocol/config"),
            estimate(ash_core::estimate_request_tokens(changed.view())),
        ),
        None,
        "ResponseEnd changes provider message boundaries, not just persistence metadata"
    );
}

#[test]
fn appending_a_new_response_boundary_preserves_the_measured_prefix() {
    let mut request = request(vec![ModelItem::Text("first answer".into())]);
    let checkpoint = checkpoint(&request);
    request
        .context
        .append_current([
            Arc::new(ModelItem::ResponseEnd),
            Arc::new(ModelItem::Input(Arc::new(Input::user("next question")))),
        ])
        .unwrap();
    assert!(checkpoint
        .calibrated_tokens(
            request.view(),
            "route",
            Some("protocol/config"),
            estimate(ash_core::estimate_request_tokens(request.view())),
        )
        .is_some());
}

#[test]
fn response_boundaries_snapshot_nonempty_checkpoint_persistence() {
    let body = PartBody::ResponseEnd {
        budget: Some(BudgetCheckpoint {
            // Persisted version 1 remains readable after the live estimator advances.
            version: 1,
            scope: RequestScope {
                identity: "route/model/system/tools".into(),
                prefix_len: 3,
                prefix_hash: "input/item/response-end".into(),
            },
            estimated_input: 12,
            observed_input: 9,
        }),
    };
    insta::assert_json_snapshot!(body, @r#"
    {
      "kind": "response_end",
      "budget": {
        "version": 1,
        "scope": {
          "identity": "route/model/system/tools",
          "prefix_len": 3,
          "prefix_hash": "input/item/response-end"
        },
        "estimated_input": 12,
        "observed_input": 9
      }
    }
    "#);
    let restored: PartBody = serde_json::from_value(serde_json::to_value(&body).unwrap()).unwrap();
    assert_eq!(restored, body);
}

#[test]
fn checkpoints_round_trip_without_entering_the_provider_projection() {
    let request = request(vec![]);
    let part = Part::new(PartBody::ResponseEnd {
        budget: Some(checkpoint(&request)),
    });
    let restored: Part = serde_json::from_value(serde_json::to_value(&part).unwrap()).unwrap();
    assert_eq!(restored, part);
    assert_eq!(
        restored.model_items("route", "openai", "model"),
        vec![ModelItem::ResponseEnd]
    );
}

#[test]
fn checkpoint_payload_bytes_are_counted_by_response_parts() {
    let request = request(vec![]);
    let checkpoint = checkpoint(&request);
    let serialized_len = serde_json::to_vec(&checkpoint).unwrap().len();
    let with = Part::new(PartBody::ResponseEnd {
        budget: Some(checkpoint),
    });
    let without = Part::new(PartBody::ResponseEnd { budget: None });
    assert_eq!(with.byte_len() - without.byte_len(), serialized_len);
}

#[test]
fn old_response_boundaries_deserialize_without_a_checkpoint() {
    let body: PartBody = serde_json::from_str(r#"{"kind":"response_end"}"#).unwrap();
    assert_eq!(body, PartBody::ResponseEnd { budget: None });
    assert_eq!(
        serde_json::to_string(&body).unwrap(),
        r#"{"kind":"response_end"}"#
    );
}

#[test]
fn explicit_replay_resets_clear_the_checkpoint_before_later_appends() {
    let mut request = request(vec![]);
    request
        .context
        .set_budget_checkpoint(Some(checkpoint(&request)));
    request
        .context
        .append_current([Arc::new(ModelItem::ContinuationReset)])
        .unwrap();
    assert!(request.context.budget_checkpoint().is_none());
}

#[test]
fn rebuilding_the_window_explicitly_clears_calibration() {
    let mut request = request(vec![]);
    request
        .context
        .set_budget_checkpoint(Some(checkpoint(&request)));
    let mut context = request.context.clone();
    context.invalidate_continuations();
    assert!(context.budget_checkpoint().is_none());
    let mut context = request.context.clone();
    context.reset_baseline(vec![], "replacement system".into());
    assert!(context.budget_checkpoint().is_none());
    let context = request.context.clone().with_summary("summary".into());
    assert!(context.budget_checkpoint().is_none());
    let mut context = request.context.clone();
    context.compact(0, "summary".into()).unwrap();
    assert!(context.budget_checkpoint().is_none());
    let mut context = request.context;
    context.compact_execution(0, "summary".into()).unwrap();
    assert!(context.budget_checkpoint().is_none());
}

#[test]
fn removing_continuations_rejects_the_old_prefix_even_if_the_estimate_grows() {
    let mut request = request(vec![ModelItem::Continuation(ash_core::Continuation {
        tools_hash: Some("old tools".into()),
        protocol: "responses".into(),
        model: "model".into(),
        data: serde_json::json!({"type": "reasoning", "encrypted_content": "opaque"}),
    })]);
    let checkpoint = checkpoint(&request);
    request.context.retain_continuations("new tools");
    request
        .context
        .append_current([Arc::new(ModelItem::Input(Arc::new(Input::user(
            "more".repeat(100),
        ))))])
        .unwrap();
    assert_eq!(
        checkpoint.calibrated_tokens(
            request.view(),
            "route",
            Some("protocol/config"),
            estimate(ash_core::estimate_request_tokens(request.view())),
        ),
        None
    );
}

#[test]
fn payload_bytes_do_not_reduce_input_budget_and_output_is_reserved_once() {
    let mut estimate = estimate(100);
    estimate.output_reserve = Some(20_000);
    estimate.payload_bytes = Some(100_000_000);
    assert_eq!(estimate.input_budget(100_000), 79_000);
    assert_eq!(estimate.input_budget(200_000), 178_976);
    assert_eq!(estimate.input_budget(10_000), 0);
    estimate.output_reserve = Some(100);
    assert_eq!(estimate.input_budget(900), 800);
}
