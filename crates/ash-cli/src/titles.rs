use std::collections::HashSet;

use ash_agent::{Agent, Runtime, Session};
use ash_core::SessionId;
use ash_tui::UiEvent;
use futures::{future::BoxFuture, stream::FuturesUnordered, FutureExt, StreamExt};

/// Naming stays independent of the active turn and follows its original session
/// across UI switches. Dropping the controller cancels all outstanding requests.
#[derive(Default)]
pub(crate) struct TitleJobs {
    pending: HashSet<SessionId>,
    jobs: FuturesUnordered<BoxFuture<'static, (SessionId, Option<String>)>>,
}

impl TitleJobs {
    pub(crate) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub(crate) fn contains(&self, id: SessionId) -> bool {
        self.pending.contains(&id)
    }

    pub(crate) fn start(
        &mut self,
        session: &Session,
        runtime: &Runtime,
        agent: &Agent,
        input: &str,
    ) -> bool {
        if session.name().is_some() || !self.pending.insert(session.id()) {
            return false;
        }
        let session = session.clone();
        let runtime = runtime.clone();
        let agent = agent.clone();
        let input = input.to_string();
        self.jobs.push(
            async move {
                let result = async {
                    let title = runtime.generate_title(&agent, &input).await?;
                    session.name_if_unnamed(title).await
                }
                .await;
                if let Err(error) = result {
                    tracing::debug!(session_id = %session.id(), %error, "automatic naming failed");
                }
                (session.id(), session.name())
            }
            .boxed(),
        );
        true
    }

    pub(crate) async fn next(&mut self) -> Option<UiEvent> {
        let (session_id, title) = self.jobs.next().await?;
        self.pending.remove(&session_id);
        Some(UiEvent::TitleChanged {
            session_id,
            title,
            pending: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{
        ModelClient, ModelEvent, ModelId, ModelRequest, ModelStream, ProtocolError, StopReason,
    };
    use std::sync::Arc;

    struct NamingModel;

    impl ModelClient for NamingModel {
        fn stream(&self, request: ModelRequest) -> Result<ModelStream, ProtocolError> {
            let prompt = request.context.current().unwrap().0.text();
            let events = [
                Ok(ModelEvent::Text(format!("Name {prompt}"))),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ];
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    #[tokio::test]
    async fn concurrent_titles_follow_their_original_sessions_and_do_not_repeat() {
        let directory = tempfile::TempDir::new().unwrap();
        let runtime = Runtime::new(Arc::new(NamingModel)).with_session_directory(directory.path());
        let agent = Agent::new(ModelId::new("test"), Vec::new());
        let first = runtime.start(&agent);
        let second = runtime.start(&agent);
        let mut jobs = TitleJobs::default();
        assert!(jobs.start(&first, &runtime, &agent, "first"));
        assert!(!jobs.start(&first, &runtime, &agent, "duplicate"));
        assert!(jobs.start(&second, &runtime, &agent, "second"));
        while !jobs.is_empty() {
            let UiEvent::TitleChanged {
                session_id,
                title,
                pending,
            } = jobs.next().await.unwrap()
            else {
                panic!("expected name update");
            };
            assert!(!pending);
            assert_eq!(
                title.as_deref(),
                Some(if session_id == first.id() {
                    "Name first"
                } else {
                    "Name second"
                })
            );
        }
        assert_eq!(first.name().as_deref(), Some("Name first"));
        assert_eq!(second.name().as_deref(), Some("Name second"));
        assert!(!jobs.start(&first, &runtime, &agent, "later turn"));
    }
}
