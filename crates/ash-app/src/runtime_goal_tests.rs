//! Runtime-boundary regressions: Store waits must not hide expiry or new controls.
use super::*;
use crate::{tests::store_root, GoalAction, GoalContinuation, GoalContinuationStatus, GoalPolicy};
use ash_core::{ModelClient, ModelRequest, ModelStream, ProtocolError};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Model(AtomicUsize);
impl ModelClient for Model {
    fn stream(&self, _: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("neither regression should admit an adapter call");
    }
}
struct Fixture {
    _directory: tempfile::TempDir,
    runtime: Runtime,
    commands: mpsc::Sender<Queued>,
    receiver: mpsc::Receiver<Queued>,
    controls: mpsc::Sender<Queued>,
    control_receiver: mpsc::Receiver<Queued>,
    model: Arc<Model>,
}
async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).await.unwrap();
    let model = Arc::new(Model::default());
    let models = Models::from_config(
        serde_json::from_value(serde_json::json!({
            "providers":{"p":{"models":{"m":{"protocol":"openai","context_window":200000}}}}
        }))
        .unwrap(),
    )
    .unwrap()
    .with_client("p/m", model.clone())
    .unwrap();
    let (commands, receiver) = mpsc::channel(8);
    let (controls, control_receiver) = mpsc::channel(8);
    let resources = Arc::new(Resources::new(
        Arc::new(AppConfig {
            data_dir: directory.path().into(),
            ..Default::default()
        }),
        commands.downgrade(),
        Arc::new(Semaphore::new(1024)),
        crate::Harness::default(),
    ));
    let runtime = Runtime::new(
        store,
        resources,
        Arc::new(parking_lot::RwLock::new(crate::models::Catalog {
            selected: "p/m".into(),
            models: Arc::new(models),
        })),
    );
    Fixture {
        _directory: directory,
        runtime,
        commands,
        receiver,
        controls,
        control_receiver,
        model,
    }
}
async fn arm(runtime: &mut Runtime, directory: &std::path::Path) -> SessionId {
    let root = store_root(&runtime.store, directory).await;
    runtime
        .store
        .update_goal(
            root,
            0,
            GoalAction::Create {
                content: "bounded runtime admission".into(),
            },
            None,
        )
        .await
        .unwrap();
    runtime
        .store
        .update_goal(root, 1, GoalAction::Activate {}, None)
        .await
        .unwrap();
    let grant = runtime
        .store
        .arm_goal(
            root,
            2,
            GoalPolicy {
                max_rounds: 1,
                max_stalled_rounds: 1,
                max_seconds: 60,
            },
        )
        .await
        .unwrap();
    assert_eq!(grant.status, GoalContinuationStatus::Armed);
    root
}
async fn view(runtime: &Runtime, root: SessionId) -> GoalContinuation {
    runtime
        .store
        .read_goal_continuation(root)
        .await
        .unwrap()
        .unwrap()
}

/// A real Store worker boundary, with panic-safe release so a failed assertion
/// cannot leave the SQLite thread parked on a forgotten channel.
pub(super) struct StoreGate {
    release: Option<std::sync::mpsc::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<()>>>,
}
impl StoreGate {
    pub(super) async fn block(store: &Store) -> Self {
        let worker = store.clone();
        let (entered, ready) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            worker
                .call(move |_| {
                    entered.send(()).unwrap();
                    gate.recv().unwrap();
                    Ok(())
                })
                .await
        });
        ready.await.unwrap();
        Self {
            release: Some(release),
            task: Some(task),
        }
    }
    pub(super) async fn open(mut self) {
        self.release.take().unwrap().send(()).unwrap();
        self.task.take().unwrap().await.unwrap().unwrap();
    }
}
impl Drop for StoreGate {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}
async fn item_count(store: &Store) -> i64 {
    store
        .call(|connection| {
            connection
                .query_row("SELECT count(*) FROM items", [], |row| row.get(0))
                .map_err(|error| AshError::Storage(error.into()))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn drain_sees_goal_armed_ahead_of_its_store_check() {
    let Fixture {
        _directory,
        mut runtime,
        ..
    } = fixture().await;
    let root = arm(&mut runtime, _directory.path()).await;
    let store = runtime.store.clone();
    store.disarm_goal(root).await.unwrap();
    let drained = store.wait_for_drain(root);
    tokio::pin!(drained);
    assert!(futures::poll!(&mut drained).is_pending());

    let gate = StoreGate::block(&store).await;
    let grant = store.arm_goal(
        root,
        2,
        GoalPolicy {
            max_rounds: 1,
            max_stalled_rounds: 1,
            max_seconds: 60,
        },
    );
    tokio::pin!(grant);
    assert!(futures::poll!(&mut grant).is_pending());
    {
        let settle = runtime.settle_drains();
        tokio::pin!(settle);
        assert!(futures::poll!(&mut settle).is_pending());
        gate.open().await;
        assert_eq!(grant.await.unwrap().status, GoalContinuationStatus::Armed);
        settle.await;
    }
    assert!(futures::poll!(&mut drained).is_pending());
    store.disarm_goal(root).await.unwrap();
    runtime.settle_drains().await;
    tokio::time::timeout(Duration::from_secs(5), drained)
        .await
        .unwrap()
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn expiry_inside_goal_admission_settles_an_existing_drain_before_waiting_for_more_events() {
    let Fixture {
        _directory,
        mut runtime,
        commands,
        receiver,
        controls,
        control_receiver,
        model,
    } = fixture().await;
    let root = arm(&mut runtime, _directory.path()).await;
    let store = runtime.store.clone();
    let before = item_count(&store).await;
    let drained = store.wait_for_drain(root);
    tokio::pin!(drained);
    assert!(futures::poll!(&mut drained).is_pending());
    runtime.settle().await.unwrap();
    assert!(
        futures::poll!(&mut drained).is_pending(),
        "an armed grant initially keeps Drain pending"
    );
    runtime.settle_pending = false;
    let gate = StoreGate::block(&store).await;
    assert!(receiver.is_empty() && control_receiver.is_empty());
    let run = runtime.run(receiver, control_receiver);
    tokio::pin!(run);
    assert!(
        futures::poll!(&mut run).is_pending(),
        "Goal admission should be waiting behind the Store gate"
    );
    // Advance only while this local run future is not polled. Real SQLite IO
    // resumes with the clock running; no keep-awake loop or auto-time advance.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::time::resume();
    gate.open().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            result = &mut drained => result.unwrap(),
            result = &mut run => panic!("Runtime ended before settling Drain: {result:?}"),
        }
    })
    .await
    .expect("expiry during Store admission must settle without another command or timer");
    assert_eq!(
        item_count(&store).await,
        before,
        "expired admission must not create a Goal input or execution"
    );
    assert!(store
        .history(store.session(root).await.unwrap().selected_branch_id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
    let (reply, closed) = oneshot::channel();
    controls
        .send(Queued {
            command: Command::Shutdown { reply },
            _bytes: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), &mut run)
        .await
        .unwrap()
        .unwrap();
    closed.await.unwrap().unwrap();
    drop(commands);
}

#[tokio::test]
async fn control_buffered_during_store_wait_yields_before_claiming_any_goal_in_a_multi_root_batch()
{
    let Fixture {
        _directory,
        mut runtime,
        commands: _commands,
        receiver,
        controls,
        mut control_receiver,
        model,
    } = fixture().await;
    let first = arm(&mut runtime, _directory.path()).await;
    let second = arm(&mut runtime, _directory.path()).await;
    let store = runtime.store.clone();
    let before = item_count(&store).await;
    let gate = StoreGate::block(&store).await;
    assert!(receiver.is_empty() && control_receiver.is_empty());
    let (reply, _fenced) = oneshot::channel();
    {
        let drive = runtime.drive_goals(&receiver, &control_receiver);
        tokio::pin!(drive);
        assert!(
            futures::poll!(&mut drive).is_pending(),
            "the command must arrive after the initial empty-channel check"
        );
        controls
            .send(Queued {
                command: Command::TestFence { reply },
                _bytes: None,
            })
            .await
            .unwrap();
        gate.open().await;
        tokio::time::timeout(Duration::from_secs(5), &mut drive)
            .await
            .unwrap()
            .unwrap();
    }
    assert!(
        runtime.active.is_empty(),
        "buffered control must precede even the first new automatic claim"
    );
    assert_eq!(item_count(&store).await, before);
    for root in [first, second] {
        let grant = view(&runtime, root).await;
        assert_eq!(grant.rounds_started, 0);
        assert_eq!(grant.in_flight, None);
        assert_eq!(grant.status, GoalContinuationStatus::Armed);
        assert!(store
            .history(store.session(root).await.unwrap().selected_branch_id)
            .await
            .unwrap()
            .is_empty());
    }
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
    assert_eq!(
        control_receiver.len(),
        1,
        "admission yields; it does not consume controls itself"
    );
    assert!(matches!(
        control_receiver.try_recv().unwrap().command,
        Command::TestFence { .. }
    ));
    runtime.resources.close().await;
    store.close().await.unwrap();
}
