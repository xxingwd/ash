use super::*;
use std::process::Command;

// Run separately: native OpenSSH binaries and an account accepted by sshd are optional.
#[tokio::test]
#[ignore = "requires ssh, ssh-keygen and /usr/sbin/sshd accepting the local test account"]
async fn non_tty_ssh_reuses_the_remote_shell_reports_disconnect_and_closes_the_local_client() {
    let ssh = tempfile::tempdir_in("/tmp").unwrap();
    let directory = ssh.path();
    for key in ["host", "client"] {
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(directory.join(key))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let host = "ash-isolated-ssh-fixture";
    let host_key = std::fs::read_to_string(directory.join("host.pub")).unwrap();
    std::fs::write(directory.join("known_hosts"), format!("{host} {host_key}")).unwrap();
    let path = directory.display();
    std::fs::write(directory.join("sshd_config"), format!(
        "HostKey {path}/host\nAuthorizedKeysFile {path}/client.pub\nStrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nPermitTTY no\nPermitUserRC no\nPidFile {path}/sshd.pid\n",
    )).unwrap();
    let connect = directory.join("connect.sh");
    std::fs::write(&connect, format!(
        "printf '%s\\n' \"$$\" > {path}/client.pid\nexec ssh -F /dev/null -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile={path}/known_hosts -o GlobalKnownHostsFile=/dev/null -o IdentitiesOnly=yes -i {path}/client -o 'ProxyCommand=/usr/sbin/sshd -i -e -f {path}/sshd_config' {host} bash --noprofile --norc\n",
    )).unwrap();

    let fixture = Fixture::open().await;
    let owner = fixture.create_session().await;
    let start = format!(
        "stty -echo; bash {}; printf 'local-connected-client-exited:%s\\n' \"$?\"",
        connect.display()
    );
    let opened = fixture
        .exec(owner, json!({"cmd":start,"tty":true,"yield_time_ms":250}))
        .await;
    let id = &opened["session_id"];
    let establish = "remote_marker=kept; cd /; printf 'fixture-ready\\n'";
    observe(&fixture, owner, id, establish, "fixture-ready\n").await;
    let state = observe(
        &fixture,
        owner,
        id,
        "printf '%s:%s\\n' \"$remote_marker\" \"$PWD\"",
        "kept:/\n",
    )
    .await;
    assert_eq!(state["pid"], opened["pid"]);
    observe(
        &fixture,
        owner,
        id,
        "exit",
        "local-connected-client-exited:0\n",
    )
    .await;

    let opened = fixture
        .exec(owner, json!({"cmd":start,"tty":true,"yield_time_ms":250}))
        .await;
    let id = &opened["session_id"];
    observe(&fixture, owner, id, establish, "fixture-ready\n").await;
    let local_client: u32 = std::fs::read_to_string(directory.join("client.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    fixture
        .write(owner, json!({"session_id":id,"close":true}))
        .await;
    assert_reaped(opened["pid"].as_u64().unwrap());
    assert_reaped(local_client.into());
    fixture.app.shutdown().await.unwrap();
}

async fn observe(
    fixture: &Fixture,
    owner: SessionId,
    id: &Value,
    command: &str,
    expected: &str,
) -> Value {
    let response = fixture
        .write(
            owner,
            json!({"session_id":id,"chars":format!("{command}\n"), "yield_time_ms":1000}),
        )
        .await;
    assert!(
        response["output"]
            .as_str()
            .unwrap()
            .replace("\r\n", "\n")
            .contains(expected),
        "{response}"
    );
    response
}
