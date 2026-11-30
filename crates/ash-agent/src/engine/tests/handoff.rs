use super::*;
use ash_core::{estimate_request_tokens, ModelItem, RequestScope};

const ORIGINAL_FACT: &str = "FACT: ledger cursor is ledger_cursor_v7";
const USER_CONSTRAINT: &str = "CONSTRAINT: never alter migrations/001.sql";
const NEW_FACT: &str = "FACT: replay checkpoint is checkpoint_42";
const RETAINED_FACT: &str = "FACT: next verification command is cargo test -p ash-core";
const BASELINE: &str = "fixed system, rebuilt independently of the handoff";

/// This fixture checks transport of evidence, not the quality of a real LLM.
/// Its summaries can only repeat markers present in the actual supplied prompt.
#[derive(Default)]
struct HandoffModel {
    prepared: Mutex<Vec<(ModelRequest, usize)>>,
    started: Mutex<Vec<ModelRequest>>,
}

impl ModelClient for HandoffModel {
    fn prepare(&self, request: ModelRequest) -> Result<PreparedModelRequest<'_>, ProtocolError> {
        let input_tokens = estimate_request_tokens(request.view());
        self.prepared
            .lock()
            .unwrap()
            .push((request.clone(), input_tokens));
        let estimate = RequestEstimate {
            input_tokens,
            output_reserve: request.max_tokens,
            payload_bytes: None,
            version: ash_core::REQUEST_ESTIMATE_VERSION,
        };
        Ok(PreparedModelRequest::with_estimate(estimate, move || {
            self.stream(request.clone())
        }))
    }

    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let text = if request.system.as_deref() == Some(compaction::SYSTEM_PROMPT) {
            let prompt = request.context.current().unwrap().0.text();
            [ORIGINAL_FACT, USER_CONSTRAINT, NEW_FACT, RETAINED_FACT]
                .into_iter()
                .filter(|marker| prompt.contains(marker))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            "verification complete".into()
        };
        self.started.lock().unwrap().push(request);
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text(text)),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

async fn accept_handoff(receiver: &mut TestReceiver) -> Vec<Part> {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("runner did not request confirmation")
            .expect("runner closed before confirmation");
        if let TestEvent::Commit(commit) = event {
            let parts = commit.parts.clone();
            commit.reply.send(Ok(commit.parts.into())).unwrap();
            return parts;
        }
    }
}

fn confirmed_handoff(parts: &[Part], covered: TurnId) -> (&str, &str) {
    assert_eq!(
        parts.len(),
        2,
        "summary and baseline are confirmed together"
    );
    let PartBody::Output(ash_core::ItemBody::ContextBaseline { values, system }) = &parts[1].body
    else {
        panic!("expected the rebuilt baseline alongside the summary");
    };
    assert!(values.is_empty());
    assert!(!system.is_empty());
    let PartBody::Output(ash_core::ItemBody::Summary {
        progress:
            ash_core::ItemSummary::Finished {
                text,
                covered: ash_core::TurnCursor::EndOfTurn { turn_id },
                ..
            },
    }) = &parts[0].body
    else {
        panic!("expected a validated finished summary");
    };
    assert_eq!(uuid::Uuid::from(*turn_id), uuid::Uuid::from(covered));
    (text, system)
}

#[tokio::test]
async fn consecutive_confirmed_compactions_merge_facts_and_user_constraints_into_later_requests() {
    let model = HandoffModel::default();
    let mut first_prefix = ModelContext::default().with_baseline(vec![], BASELINE.into());
    first_prefix.push(
        Input::user(format!("Inspect the ledger. {USER_CONSTRAINT}")),
        vec![Arc::new(ModelItem::Text(format!(
            "{ORIGINAL_FACT}\n{}",
            "irrelevant first-round trace\n".repeat(1500)
        )))],
    );
    let context = first_prefix.clone().with_current(
        Input::user("Now inspect replay state"),
        vec![Arc::new(ModelItem::Text(format!(
            "{NEW_FACT}\n{}",
            "irrelevant second-round trace\n".repeat(500)
        )))],
    );
    let (mut runner, mut receiver) = confirmation_runner(
        &model,
        Agent::new(ash_core::ModelId::new("test"), vec![]).with_max_context_tokens(100_000),
        context,
    );
    let first_covered = TurnId::new();
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: first_covered,
        },
        execution: false,
        prefix: first_prefix,
    }));
    let before_first = estimate_request_tokens(runner.request(runner.state.context.clone()).view());
    let (result, first_parts) = tokio::join!(runner.compact(), accept_handoff(&mut receiver));
    drop(result.expect("first candidate must pass the real gain validation"));
    let (first_summary, first_baseline) = confirmed_handoff(&first_parts, first_covered);
    assert!(first_summary.contains(ORIGINAL_FACT));
    assert!(first_summary.contains(USER_CONSTRAINT));
    assert!(
        !first_summary.contains(NEW_FACT),
        "only the planned prefix is summarized"
    );
    assert_eq!(runner.state.context.summary(), Some(first_summary));
    assert_eq!(runner.state.context.system(), Some(first_baseline));
    let after_first = estimate_request_tokens(runner.request(runner.state.context.clone()).view());
    assert!(after_first < before_first);
    assert!(runner.state.compaction.is_none());

    // The next real prefix contains the first installed summary plus new evidence.
    // No handoff is synthesized or injected between the two compaction calls.
    let second_prefix = runner.state.context.clone().finish_current();
    runner.state.context = second_prefix.clone().with_current(
        Input::user(format!("Verify the result. {RETAINED_FACT}")),
        vec![],
    );
    let second_covered = TurnId::new();
    runner.state.compaction = Some(Arc::new(CompactionPlan {
        covered: ash_core::TurnCursor::EndOfTurn {
            turn_id: second_covered,
        },
        execution: false,
        prefix: second_prefix,
    }));
    let before_second =
        estimate_request_tokens(runner.request(runner.state.context.clone()).view());
    let (result, second_parts) = tokio::join!(runner.compact(), accept_handoff(&mut receiver));
    drop(result.expect("second candidate must pass the real gain validation"));
    let (second_summary, second_baseline) = confirmed_handoff(&second_parts, second_covered);
    for marker in [ORIGINAL_FACT, USER_CONSTRAINT, NEW_FACT] {
        assert!(
            second_summary.contains(marker),
            "missing handoff marker: {marker}"
        );
    }
    assert!(!second_summary.contains(RETAINED_FACT));
    assert_eq!(runner.state.context.summary(), Some(second_summary));
    assert_eq!(runner.state.context.system(), Some(second_baseline));
    let after_second = estimate_request_tokens(runner.request(runner.state.context.clone()).view());
    assert!(after_second < before_second);
    assert!(runner.state.compaction.is_none());

    let (result, _) = tokio::join!(runner.run_loop(), accept_handoff(&mut receiver));
    assert_eq!(result.unwrap(), TurnResult::Stopped(StopReason::EndTurn));
    let started = model.started.lock().unwrap();
    assert_eq!(
        started.len(),
        3,
        "two summary generations and one normal request"
    );
    let first_prompt = started[0].context.current().unwrap().0.text();
    let second_prompt = started[1].context.current().unwrap().0.text();
    assert!(first_prompt.contains(ORIGINAL_FACT));
    assert!(first_prompt.contains(USER_CONSTRAINT));
    assert!(!first_prompt.contains(NEW_FACT));
    for marker in [ORIGINAL_FACT, USER_CONSTRAINT, NEW_FACT] {
        assert!(
            second_prompt.contains(marker),
            "missing second-summary input: {marker}"
        );
        assert!(
            started[2].context.summary().unwrap().contains(marker),
            "missing normal-request handoff: {marker}"
        );
    }
    assert!(!second_prompt.contains(RETAINED_FACT));
    assert!(started[2]
        .context
        .current()
        .unwrap()
        .0
        .text()
        .contains(RETAINED_FACT));
    assert_eq!(started[2].system.as_deref(), Some(second_baseline));
    assert_ne!(
        RequestScope::capture(started[0].view(), "test", None),
        RequestScope::capture(started[1].view(), "test", None),
        "the two generations must summarize different actual request scopes"
    );
    let prepared = model.prepared.lock().unwrap();
    for count in [before_first, after_first, before_second, after_second] {
        assert!(prepared.iter().any(|(_, tokens)| *tokens == count));
    }
}
