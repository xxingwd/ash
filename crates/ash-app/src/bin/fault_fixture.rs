//! Deterministic host used to kill a real process at one crash window.
//!
//! `ASH_FAULT_MODE=claim` pauses after the claim transaction and before the execution
//! task is spawned. `effect` writes a marker and blocks inside the tool, before
//! Output commit. `commit` lets the tool finish, commits that Output, then holds
//! the next model call so the process can be killed with the Output already durable.
use ash_app::{App, AppConfig, Harness, Models};
use ash_core::{
    ItemId, ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId,
    StopReason, ToolCallId,
};
use std::{
    io::{stdout, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

struct FaultModel {
    mode: String,
    calls: AtomicUsize,
}

impl ModelClient for FaultModel {
    fn stream(&self, _: ModelRequest) -> Result<ModelStream, ProtocolError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call > 0 {
            std::fs::write(std::env::var_os("ASH_FAULT_READY").unwrap(), "committed").unwrap();
            return Ok(Box::pin(futures::stream::pending()));
        }
        let command = if self.mode == "effect" {
            "printf effect > \"$ASH_FAULT_MARKER\" && sleep 300"
        } else {
            "printf commit > \"$ASH_FAULT_MARKER\""
        };
        let arguments = serde_json::json!({ "command": command }).to_string();
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Usage(ash_core::ModelUsage {
                input_tokens: Some(4),
                output_tokens: Some(1),
                complete: true,
                ..Default::default()
            })),
            Ok(ModelEvent::ToolCall {
                id: ToolCallId::from_provider("fault-tool"),
                name: "bash".into(),
                arguments,
            }),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let data = PathBuf::from(std::env::var("ASH_FAULT_DATA")?);
    let work = PathBuf::from(std::env::var("ASH_FAULT_WORK")?);
    let mode = std::env::var("ASH_FAULT_MODE")?;
    std::fs::create_dir_all(&data)?;
    std::fs::create_dir_all(&work)?;
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers": { "p": { "api_key": "test", "models": { "m": { "protocol": "openai", "context_window": 200000 } } } }
    }))?)?
    .with_client("p/m", Arc::new(FaultModel { mode, calls: AtomicUsize::new(0) }))?;
    let bash = ash_tools::tools(&work)?
        .into_iter()
        .find(|tool| tool.name() == "bash")
        .unwrap();
    let app = App::open_with_harness(
        AppConfig {
            data_dir: data,
            ..Default::default()
        },
        Arc::new(models),
        Harness::custom(vec![bash], vec![]),
    )
    .await?;
    let project = app.create_project(work, None).await?;
    let session = SessionId::new();
    let entry = ItemId::new();
    let mut output = stdout().lock();
    writeln!(
        output,
        "{}",
        serde_json::json!({ "session_id": session.to_string(), "input_item_id": entry.to_string() })
    )?;
    output.flush()?;
    app.start_session(session, project.id, "p/m".into(), entry, "fault".into())
        .await?;
    std::future::pending::<()>().await;
    Ok(())
}
