use super::*;
use std::time::Duration;
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(5);

// The test owns the Runtime's receiver and controls acknowledgement and task exit
// separately, without opening a Store or relying on scheduler timing.
struct Fixture {
    app: App,
    controls: mpsc::Receiver<Queued>,
    exit: oneshot::Sender<Result<()>>,
}

fn fixture() -> Fixture {
    let config = Arc::new(AppConfig::default());
    let (sender, _commands) = mpsc::channel(1);
    let (control, controls) = mpsc::channel(1);
    let (exit, finish) = oneshot::channel();
    let executor = Handle::current();
    let task = executor.spawn(async move { finish.await.unwrap() });
    Fixture {
        app: App {
            terminals: crate::terminal::Terminals::new(&config.data_dir),
            config,
            instance_id: uuid::Uuid::new_v4(),
            sender,
            control,
            bytes: Arc::new(Semaphore::new(1)),
            closing: AtomicBool::new(false),
            executor,
            task: Mutex::new(Some(task)),
        },
        controls,
        exit,
    }
}

async fn shutdown_command(controls: &mut mpsc::Receiver<Queued>) -> oneshot::Sender<Result<()>> {
    match timeout(DEADLINE, controls.recv()).await.unwrap() {
        Some(Queued {
            command: Command::Shutdown { reply },
            ..
        }) => reply,
        _ => panic!("shutdown did not reach the Runtime"),
    }
}

#[tokio::test]
async fn shutdown_is_sent_even_if_waiter_is_dropped_with_a_full_control_channel() {
    let Fixture {
        app,
        mut controls,
        exit,
    } = fixture();
    let (reply, _) = oneshot::channel();
    assert!(app
        .control
        .try_send(Queued {
            command: Command::Projects { reply },
            _bytes: None,
        })
        .is_ok());
    {
        let shutdown = app.shutdown();
        tokio::pin!(shutdown);
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
    }
    // Free the slot only after dropping the caller; do not start a second waiter.
    assert!(controls.try_recv().is_ok());
    let reply = shutdown_command(&mut controls).await;
    reply.send(Ok(())).unwrap();
    exit.send(Ok(())).unwrap();
    timeout(DEADLINE, app.shutdown()).await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_retry_joins_runtime_after_first_waiter_dropped() {
    let Fixture {
        app,
        mut controls,
        exit,
    } = fixture();
    {
        let shutdown = app.shutdown();
        tokio::pin!(shutdown);
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
        let reply = shutdown_command(&mut controls).await;
        reply.send(Ok(())).unwrap();
        assert!(futures::poll!(shutdown.as_mut()).is_pending());
    }

    let retry = app.shutdown();
    tokio::pin!(retry);
    assert!(futures::poll!(retry.as_mut()).is_pending());
    exit.send(Err(AppError::Conflict.into())).unwrap();
    assert!(matches!(
        timeout(DEADLINE, retry).await.unwrap(),
        Err(AshError::App(AppError::Conflict))
    ));
}
