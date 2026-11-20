//! Revisioned Goal facts with explicit execution, not an automatic continuation loop.
use ash_app::{App, AppConfig, GoalAction, Models};
use ash_core::{
    ItemBody, ItemId, ItemRef, MessageContent, MessageSource, ModelClient, ModelEvent,
    ModelRequest, ModelStream, ProtocolError, Reference, SessionId, StopReason,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Default)]
struct Fixture(AtomicUsize);
impl ModelClient for Fixture {
    fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let visible = request.context.effective_context().iter().any(|record| {
            matches!(&record.update, ash_core::ContextUpdate::Section { source, key, text: Some(text) }
                if source == "goal" && key == "current" && text.contains("Inspect the temporary project"))
        });
        if !visible {
            return Err(ProtocolError::InvalidRequest(
                "expected structured Goal projection".into(),
            ));
        }
        Ok(Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text("Fixture inspection recorded. This is a completion claim, not independent verification.".into())),
            Ok(ModelEvent::Stop(StopReason::EndTurn)),
        ])))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let client = Arc::new(Fixture::default());
    let models = Models::from_config(serde_json::from_value(serde_json::json!({
        "providers":{"fixture":{"models":{"model":{"protocol":"openai","context_window":200000}}}}
    }))?)?
    .with_client("fixture/model", client.clone())?;
    let app = App::open(
        AppConfig {
            data_dir: directory.path().join("data"),
            ..Default::default()
        },
        Arc::new(models),
    )
    .await?;
    let project = app.create_project(directory.path().into(), None).await?;
    let session = SessionId::new();
    app.create_session(session, project.id, None, None).await?;
    let created = app
        .update_goal(
            session,
            0,
            GoalAction::Create {
                content: "Inspect the temporary project".into(),
            },
        )
        .await?;
    let active = app
        .update_goal(session, created.revision, GoalAction::Activate {})
        .await?;
    app.drain(session).await?;
    anyhow::ensure!(
        client.0.load(Ordering::SeqCst) == 0,
        "Goal state must not start work"
    );

    let branch = app.session(session).await?.session.selected_branch_id;
    app.followup(
        branch,
        ItemId::new(),
        "Explicitly inspect this fixture".into(),
        None,
    )
    .await?;
    app.drain(session).await?;
    let history = app.export_history(session).await?;
    let assistant = history
        .iter()
        .flat_map(|(_, items)| items)
        .find(|item| {
            matches!(&item.body, ItemBody::Message { source: MessageSource::Assistant, content, .. }
            if content.iter().any(|part| matches!(part, MessageContent::Text { .. })))
        })
        .ok_or_else(|| anyhow::anyhow!("missing confirmed assistant text"))?;
    let completed = app
        .update_goal(
            session,
            active.revision,
            GoalAction::Complete {
                claim: "Fixture inspection response recorded".into(),
                evidence: vec![Reference::Item {
                    target: ItemRef {
                        session_id: session,
                        item_id: assistant.id,
                        content_index: None,
                    },
                }],
            },
        )
        .await?;
    println!("{}", serde_json::to_string_pretty(&completed)?);
    app.update_goal(session, completed.revision, GoalAction::Clear {})
        .await?;
    anyhow::ensure!(
        app.export_history(session).await? == history,
        "clearing a Goal must not clear history"
    );
    anyhow::ensure!(
        client.0.load(Ordering::SeqCst) == 1,
        "only explicit input may run the fixture model"
    );
    app.shutdown().await?;
    Ok(())
}
