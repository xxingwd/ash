//! Runtime-owned, process-local jobs for the trusted Flat host.

use crate::storage::Result;
use ash_core::{AppError, AshError, CancellationToken, SessionId};
use std::{collections::HashMap, future::Future, pin::Pin};
use tokio::task::{Id, JoinSet};
use uuid::Uuid;

/// Trusted in-process work. Cancellation is cooperative: the future must
/// retire anything it owns before returning, including after cancellation.
pub type BackgroundWork = Box<
    dyn FnOnce(
            CancellationToken,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<(), AshError>> + Send>>
        + Send,
>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundTask {
    pub id: Uuid,
    pub session: SessionId,
    pub root: SessionId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackgroundOutcome {
    Finished,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundCompletion {
    pub task: BackgroundTask,
    pub outcome: BackgroundOutcome,
}

struct Active {
    task: BackgroundTask,
    cancellation: CancellationToken,
}

/// The Runtime must join all work after requesting shutdown cancellation;
/// dropping this manager is not successful retirement.
#[derive(Default)]
pub(crate) struct BackgroundTasks {
    jobs: JoinSet<BackgroundOutcome>,
    active: HashMap<Id, Active>,
}

impl BackgroundTasks {
    pub(crate) fn start(&mut self, task: BackgroundTask, work: BackgroundWork) -> Result<()> {
        if self.active.values().any(|active| active.task.id == task.id) {
            return Err(AppError::Conflict.into());
        }
        let cancellation = CancellationToken::new();
        let run_cancel = cancellation.clone();
        let handle = self.jobs.spawn(async move {
            if run_cancel.is_cancelled() {
                return BackgroundOutcome::Cancelled;
            }
            // Do not race the work against cancellation and drop it. The task
            // remains active while its future is cleaning up.
            let result = work(run_cancel.clone()).await;
            if run_cancel.is_cancelled() || matches!(result, Err(AshError::Cancelled)) {
                BackgroundOutcome::Cancelled
            } else if result.is_ok() {
                BackgroundOutcome::Finished
            } else {
                BackgroundOutcome::Failed
            }
        });
        self.active
            .insert(handle.id(), Active { task, cancellation });
        Ok(())
    }

    pub(crate) fn cancel_scope(&self, scope: SessionId) {
        for active in self
            .active
            .values()
            .filter(|active| active.task.session == scope || active.task.root == scope)
        {
            active.cancellation.cancel();
        }
    }

    pub(crate) fn cancel_all(&self) {
        for active in self.active.values() {
            active.cancellation.cancel();
        }
    }

    pub(crate) fn has_root(&self, root: SessionId) -> bool {
        self.active.values().any(|active| active.task.root == root)
    }

    #[cfg(test)]
    fn has_session(&self, session: SessionId) -> bool {
        self.active
            .values()
            .any(|active| active.task.session == session)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Cancel-safe in Runtime's select: nothing is removed until a join returns.
    pub(crate) async fn join(&mut self) -> Result<Option<BackgroundCompletion>> {
        let Some(joined) = self.jobs.join_next_with_id().await else {
            return if self.is_empty() {
                Ok(None)
            } else {
                Err(AppError::Conflict.into())
            };
        };
        let (id, outcome) = match joined {
            Ok((id, outcome)) => (id, outcome),
            Err(error) => (error.id(), BackgroundOutcome::Interrupted),
        };
        let active = self.active.remove(&id).ok_or(AppError::Conflict)?;
        Ok(Some(BackgroundCompletion {
            task: active.task,
            outcome,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    fn task(session: SessionId, root: SessionId) -> BackgroundTask {
        BackgroundTask {
            id: Uuid::new_v4(),
            session,
            root,
        }
    }

    fn waiting() -> BackgroundWork {
        Box::new(|cancel| {
            Box::pin(async move {
                cancel.cancelled().await;
                Ok(())
            })
        })
    }

    #[tokio::test]
    async fn scope_cancellation_does_not_retire_work_until_cleanup_finishes() {
        let mut tasks = BackgroundTasks::default();
        let root = SessionId::new();
        let child = SessionId::new();
        let sibling = task(SessionId::new(), root);
        let outside_root = SessionId::new();
        let outside = task(outside_root, outside_root);
        let job = task(child, root);
        let (running, ready) = oneshot::channel();
        let (cancelled, requested) = oneshot::channel();
        let (release, cleanup) = oneshot::channel();
        tasks
            .start(
                job,
                Box::new(|cancel| {
                    Box::pin(async move {
                        running.send(()).unwrap();
                        cancel.cancelled().await;
                        cancelled.send(()).unwrap();
                        cleanup.await.unwrap();
                        Ok(())
                    })
                }),
            )
            .unwrap();
        tasks.start(sibling, waiting()).unwrap();
        tasks.start(outside, waiting()).unwrap();
        ready.await.unwrap();
        tasks.cancel_scope(child);
        requested.await.unwrap();
        tokio::select! {
            biased;
            joined = tasks.join() => panic!("retired during cleanup or cancelled a different scope: {joined:?}"),
            () = std::future::ready(()) => {},
        }
        assert!(tasks.has_session(child));
        release.send(()).unwrap();
        assert_eq!(
            tasks.join().await.unwrap(),
            Some(BackgroundCompletion {
                task: job,
                outcome: BackgroundOutcome::Cancelled,
            })
        );
        assert!(!tasks.has_session(child));
        assert!(tasks.has_root(root));
        tasks.cancel_scope(root);
        assert_eq!(tasks.join().await.unwrap().unwrap().task, sibling);
        assert!(!tasks.has_root(root));
        assert!(tasks.has_root(outside_root));
        tasks.cancel_all();
        assert_eq!(tasks.join().await.unwrap().unwrap().task, outside);
        assert!(tasks.is_empty());
    }

    #[tokio::test]
    async fn cancellation_before_first_poll_does_not_invoke_work() {
        let mut tasks = BackgroundTasks::default();
        let root = SessionId::new();
        let job = task(root, root);
        tasks
            .start(job, Box::new(|_| panic!("work already cancelled")))
            .unwrap();
        tasks.cancel_scope(root);
        assert_eq!(
            tasks.join().await.unwrap(),
            Some(BackgroundCompletion {
                task: job,
                outcome: BackgroundOutcome::Cancelled,
            })
        );
    }

    #[tokio::test]
    async fn jobs_share_a_root_and_cancel_together() {
        let mut tasks = BackgroundTasks::default();
        let root = SessionId::new();
        for _ in 0..20 {
            let job = task(SessionId::new(), root);
            tasks.start(job, waiting()).unwrap();
            assert!(matches!(
                tasks.start(job, waiting()),
                Err(AshError::App(AppError::Conflict))
            ));
        }
        tasks.cancel_scope(root);
        for _ in 0..20 {
            assert_eq!(
                tasks.join().await.unwrap().unwrap().outcome,
                BackgroundOutcome::Cancelled
            );
        }
        assert!(tasks.is_empty());
    }

    #[tokio::test]
    async fn joins_identify_success_failure_and_panic_without_exposing_error_text() {
        let mut tasks = BackgroundTasks::default();
        let root = SessionId::new();
        let ok = task(root, root);
        let failed = task(root, root);
        let interrupted = task(root, root);
        tasks
            .start(ok, Box::new(|_| Box::pin(async { Ok(()) })))
            .unwrap();
        tasks
            .start(
                failed,
                Box::new(|_| Box::pin(async { Err(AppError::Forbidden.into()) })),
            )
            .unwrap();
        tasks
            .start(interrupted, Box::new(|_| panic!("fixture interrupted")))
            .unwrap();
        let mut results = HashMap::new();
        while let Some(completion) = tasks.join().await.unwrap() {
            results.insert(completion.task.id, completion.outcome);
        }
        assert_eq!(
            results,
            HashMap::from([
                (ok.id, BackgroundOutcome::Finished),
                (failed.id, BackgroundOutcome::Failed),
                (interrupted.id, BackgroundOutcome::Interrupted),
            ])
        );
    }
}
