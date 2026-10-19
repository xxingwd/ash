//! Ctrl-C must stop the root and exit without leaving the turn running.
use std::{
    io::{BufReader, Read},
    net::TcpListener,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
#[test]
fn ctrl_c_stops_the_running_turn_and_exits() {
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join(".ash");
    std::fs::create_dir_all(&data).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = accepted.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let mut buffer = [0; 1024];
            let _ = std::io::Read::read(&mut &stream, &mut buffer);
            thread::sleep(Duration::from_secs(30));
        }
    });
    std::fs::write(
        data.join("model.yaml"),
        format!(
            "providers:\n  local:\n    base_url: http://{address}\n    api_key: test\n    models:\n      hang:\n        protocol: openai\n        context_window: 8000\n"
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ash"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("RUST_LOG", "error")
        .args(["run", "-m", "local/hang", "inspect this directory"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !accepted.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "model request did not start"
        );
        if let Some(status) = child.try_wait().unwrap() {
            let mut error = String::new();
            let _ = BufReader::new(child.stderr.take().unwrap()).read_to_string(&mut error);
            panic!("cli exited before Ctrl-C: {status}: {error}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let status = child.wait().unwrap();
    let mut error = String::new();
    let _ = BufReader::new(child.stderr.take().unwrap()).read_to_string(&mut error);
    assert!(!status.success(), "{error}");
    assert!(error.contains("cancelled"), "{error}");
    let connection = rusqlite::Connection::open(data.join("ash.sqlite3")).unwrap();
    let result: String = connection
        .query_row(
            "SELECT result FROM messages WHERE execution_kind='finished'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(result.contains("cancelled"), "{result}");
    let pending: i64 = connection
        .query_row(
            "SELECT count(*) FROM messages WHERE delivery_kind='queued'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending, 0);
}
