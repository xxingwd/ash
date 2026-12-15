use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy)]
enum RetryEnd {
    Recover,
    Fail,
    Stop,
}

struct RetryModel {
    end: RetryEnd,
    calls: AtomicUsize,
}

impl ModelClient for RetryModel {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        assert!(request.context.history().is_empty());
        let (input, current) = request.context.current().unwrap();
        assert_eq!(input, &ash_core::Input::user("one accepted input"));
        assert!(
            current.is_empty(),
            "failed draft must not enter the new request"
        );
        let events = match self.calls.fetch_add(1, Ordering::SeqCst) {
            0 => vec![
                Ok(ModelEvent::Text("partial".into())),
                Err(ProtocolError::Request("PRIVATE RETRY FAILURE".into())),
            ],
            1 => match self.end {
                RetryEnd::Recover => vec![
                    Ok(ModelEvent::Text("recovered".into())),
                    Ok(ModelEvent::Stop(StopReason::EndTurn)),
                ],
                RetryEnd::Fail => vec![Err(ProtocolError::InvalidResponse(
                    "PRIVATE FINAL FAILURE".into(),
                ))],
                RetryEnd::Stop => panic!("Stop should cancel during backoff"),
            },
            _ => panic!("unexpected attempt"),
        };
        Ok(Box::pin(stream::iter(events)))
    }
}

async fn execution_batch(
    out: &mut mpsc::Receiver<Outbound>,
    predicate: impl Fn(&Value) -> bool,
) -> (Value, Value) {
    loop {
        let frame = frame(out).await;
        if let Some(events) = frame["params"]["events"].as_array() {
            if let Some(event) = events
                .iter()
                .find(|event| event["type"] == "execution.updated" && predicate(event))
            {
                return (Value::Array(events.clone()), event.clone());
            }
        }
    }
}

#[tokio::test]
async fn retry_is_ephemeral_and_settles_incomplete_output_before_recovery_stop_or_failure() {
    for end in [RetryEnd::Recover, RetryEnd::Fail, RetryEnd::Stop] {
        let model = Arc::new(RetryModel {
            end,
            calls: AtomicUsize::new(0),
        });
        let (app, project) = App::session_fixture(model.clone()).await.unwrap();
        let scope = app
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let app = Arc::new(app);
        let (watch, mut out) = connection(app.clone());
        let (reader, mut read) = connection(app.clone());
        initialize(&watch, &mut out).await;
        initialize(&reader, &mut read).await;
        let open = json!({"jsonrpc":"2.0","id":1,"method":"watch/open","params":{"kind":"session","session_id":scope.session_id,"branch_id":scope.branch_id}});
        request(&watch, open.clone()).await;
        frame(&mut out).await;
        let input = ItemId::new();
        request(
            &reader,
            reasoning_send(
                scope.branch_id,
                &json!(input),
                &ash_core::Input::user("one accepted input"),
            ),
        )
        .await;
        assert_eq!(frame(&mut read).await.get("result"), Some(&Value::Null));
        let (attempt, retry) = execution_batch(&mut out, |event| !event["retry"].is_null()).await;
        let partial = &attempt[0]["item"];
        assert_eq!(attempt[0]["type"], "message.ended");
        assert_eq!(partial["content"][0]["text"], "partial");
        assert_eq!(partial["incomplete"], true);
        assert_eq!(retry["retry"]["attempt"], 2);
        assert!(retry["retry"]["max_attempts"].as_u64().unwrap() >= 2);
        assert_eq!(retry["retry"]["error"]["code"], "provider_unavailable");
        assert_eq!(retry["held_input_ids"], json!([input]));
        assert!(!attempt.to_string().contains("PRIVATE"));
        request(&reader, open).await;
        let reopened = frame(&mut read).await["result"].clone();
        assert_eq!(reopened["state"]["retry"], retry["retry"]);
        assert_eq!(reopened["state"]["execution_id"], retry["execution_id"]);
        assert_eq!(reopened["state"]["history_head"], partial["position"]);
        assert_eq!(reopened["live_items"], json!([]));
        if matches!(end, RetryEnd::Stop) {
            app.stop(scope.session_id).await.unwrap();
        } else if matches!(end, RetryEnd::Recover) {
            let (recovered, _) = execution_batch(&mut out, |event| {
                event["execution_id"] == retry["execution_id"] && event["retry"].is_null()
            })
            .await;
            assert_eq!(recovered[0]["type"], "message.ended");
            assert_ne!(recovered[0]["item"]["id"], partial["id"]);
            assert_eq!(recovered[0]["item"]["content"][0]["text"], "recovered");
        }
        let (closed, execution) =
            execution_batch(&mut out, |event| event["execution_id"].is_null()).await;
        assert_eq!(execution["retry"], Value::Null);
        assert_eq!(execution["held_input_ids"], json!([]));
        assert_eq!(
            model.calls.load(Ordering::SeqCst),
            if matches!(end, RetryEnd::Stop) { 1 } else { 2 }
        );
        let errors = closed
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "error.added")
            .collect::<Vec<_>>();
        if matches!(end, RetryEnd::Fail) {
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0]["item"]["code"], "execution_failed");
        } else {
            assert!(errors.is_empty());
        }
        assert!(!closed.to_string().contains("PRIVATE"));
        watch.closed.cancel();
        reader.closed.cancel();
        app.shutdown().await.unwrap();
    }
}
