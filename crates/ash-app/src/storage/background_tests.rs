use super::*;
use crate::session_publication::{Delivery, Event, SessionStatus};
use ash_core::{AshError, ModelClient, ModelRequest, ModelStream, ProtocolError, SessionId};
use std::time::Duration;
use tokio::sync::oneshot;

struct Never;
impl ModelClient for Never {
    fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        panic!("background work does not start the model")
    }
}

#[tokio::test]
async fn background_stop_awaits_cleanup_and_publishes_only_to_the_owner() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let owner = app
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let other = app
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let opening = app.watch_session(owner).await.unwrap();
        assert!(opening.snapshot().tasks.is_empty());
        let mut watch = opening.start_after_snapshot();
        let (started_tx, started) = oneshot::channel();
        let (cancelled_tx, cancelled) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        let id = app
            .start_background_task(owner, "Check build".into(), move |cancel| async move {
                started_tx.send(()).unwrap();
                cancel.cancelled().await;
                cancelled_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(())
            })
            .await
            .unwrap();
        started.await.unwrap();
        let Some(Delivery::Batch(batch)) = watch.recv().await else {
            panic!("expected task update")
        };
        let [Event::TasksUpdated(tasks)] = batch.events.as_ref() else {
            panic!("expected only task summaries")
        };
        assert_eq!(tasks[0].id, id);
        assert_eq!(tasks[0].phase, TaskPhase::Running);
        assert_eq!(
            app.watch_session(owner).await.unwrap().snapshot().tasks,
            *tasks
        );
        assert!(app
            .watch_session(other)
            .await
            .unwrap()
            .snapshot()
            .tasks
            .is_empty());
        assert_eq!(
            app.read_session(owner.session_id).await.unwrap().status,
            SessionStatus::Idle
        );
        assert!(matches!(
            app.set_archived(owner.session_id, true, 0).await,
            Err(AshError::App(AppError::Busy))
        ));

        let stop = app.stop(owner.session_id);
        let drain = app.drain(owner.session_id);
        tokio::pin!(stop, drain);
        tokio::select! {
            result = &mut stop => panic!("Stop returned before cancellation: {result:?}"),
            result = &mut drain => panic!("Drain returned while work was active: {result:?}"),
            result = cancelled => result.unwrap(),
        }
        assert_eq!(
            app.watch_session(owner).await.unwrap().snapshot().tasks[0].phase,
            TaskPhase::Running
        );
        release.send(()).unwrap();
        stop.await.unwrap();
        drain.await.unwrap();
        assert_eq!(
            app.watch_session(owner).await.unwrap().snapshot().tasks[0].phase,
            TaskPhase::Cancelled
        );
        assert!(matches!(
            app.start_background_task(owner, "No restart".into(), |_| async {
                panic!("stopped task ran")
            })
            .await,
            Err(AshError::App(AppError::Busy))
        ));
        app.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn background_failed_work_settles_without_creating_history_or_waking_a_model() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (app, project) = crate::App::session_fixture(Arc::new(Never)).await.unwrap();
        let scope = app
            .create_session(SessionId::new(), project, None)
            .await
            .unwrap();
        let id = app
            .start_background_task(scope, "Check".into(), |_| async {
                Err(AppError::Conflict.into())
            })
            .await
            .unwrap();
        app.drain(scope.session_id).await.unwrap();
        let view = app.watch_session(scope).await.unwrap();
        assert_eq!(view.snapshot().tasks[0].id, id);
        assert_eq!(view.snapshot().tasks[0].phase, TaskPhase::Failed);
        assert_eq!(view.snapshot().baseline.history_head, None);
        assert_eq!(view.snapshot().baseline.queue.total, 0);
        app.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}
