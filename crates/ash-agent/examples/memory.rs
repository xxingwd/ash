use ash_agent::{engine::Limits, memory, Agent};
use ash_core::{
    define_tool, AshError, CancellationToken, Input, MessageResult, ModelClient, ModelContext,
    ModelEvent, ModelRequest, ModelStream, ModelUsage, PartBody, ProtocolError, StopReason,
    ToolCallId, ToolContext, ToolError, ToolOutput, ToolProgress,
};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::Semaphore;

struct Mock(AtomicUsize);
impl ModelClient for Mock {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let round = self.0.fetch_add(1, Ordering::SeqCst);
        let event = if round == 0 {
            assert_eq!(request.context.current().unwrap().0.text(), "say hello");
            ModelEvent::ToolCall {
                id: ToolCallId::new(),
                name: "hello".into(),
                arguments: "{}".into(),
            }
        } else {
            assert!(request.context.current().unwrap().1.iter().any(|item| matches!(item.as_ref(), ash_core::ModelItem::ToolCall(call) if call.result.is_ok())));
            ModelEvent::Text("Hello from the SDK".into())
        };
        Ok(Box::pin(futures::stream::iter([
            Ok(event),
            Ok(ModelEvent::Usage(ModelUsage {
                input_tokens: Some(10),
                output_tokens: Some(2),
                complete: true,
                ..Default::default()
            })),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}
async fn hello(_: ToolContext, _: Value) -> Result<ToolOutput, ToolError> {
    Ok("tool said hello".into())
}

struct Broken;
impl ModelClient for Broken {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        Err(ProtocolError::Auth {
            message: "mock authentication failure".into(),
        })
    }
}

fn request(cancellation: CancellationToken) -> memory::RunRequest {
    memory::RunRequest::new(
        ModelContext::default().with_current(Input::from("say hello"), vec![]),
        cancellation,
        Limits {
            models: Arc::new(Semaphore::new(1)),
            tools: Arc::new(Semaphore::new(1)),
        },
    )
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let agent = Agent::new(
        ash_core::ModelId::new("mock"),
        vec![define_tool("hello", "Return a greeting", hello)?],
    );
    let (mut handle, observer) = memory::run(
        Arc::new(Mock(AtomicUsize::new(0))),
        agent,
        request(CancellationToken::new()),
    )?;
    // No observation loop or host protocol responses are required.
    drop(observer);
    let result = handle.wait().await?;
    assert_eq!(
        result.outcome.result,
        MessageResult::Stopped(StopReason::EndTurn)
    );
    assert!(result.error.is_none());
    assert!(result.parts.iter().any(|part| matches!(
        &part.body,
        PartBody::Tool {
            progress: ToolProgress::Finished { result: Ok(_), .. },
            ..
        }
    )));
    assert!(result
        .parts
        .iter()
        .any(|part| matches!(&part.body, PartBody::Text { text } if text == "Hello from the SDK")));
    assert_eq!(result.outcome.usage.input_tokens, 20);
    assert_eq!(result.outcome.usage.output_tokens, 4);
    // Local adapter/capacity counts are not provider delivery or billing evidence.
    assert_eq!(result.stats.attempts, 2);
    assert_eq!(result.stats.capacity_requests, 2);
    assert_eq!(result.stats.preparations, 2);
    assert_eq!(result.stats.preparation_failures, 0);
    assert_eq!(result.stats.capacity_timeouts, 0);

    let (mut failed, _) = memory::run(
        Arc::new(Broken),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(CancellationToken::new()),
    )?;
    match failed.wait().await?.error {
        Some(AshError::Protocol(ProtocolError::Auth { .. })) => {
            println!("typed authentication failure")
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let (mut cancelled, _) = memory::run(
        Arc::new(Broken),
        Agent::new(ash_core::ModelId::new("mock"), vec![]),
        request(cancellation),
    )?;
    assert_eq!(
        cancelled.wait().await?.outcome.result,
        MessageResult::Cancelled
    );
    Ok(())
}
