use std::process::{Command, Stdio};

fn nocap() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nocap"));
    command.stdin(Stdio::null()).env("NOCAP_LANG", "en");
    command
}

#[test]
fn occupied_port_stops_startup_before_any_store_recovery() {
    let occupied = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let dir = std::env::temp_dir().join(format!("nocap-busy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let running = br#"{"bots":[{"id":"build","enabled":false}],"runtime":{"build":{"status":"running","active_run_id":"current"}}}"#;
    std::fs::write(dir.join("bots.json"), running).unwrap();
    let output = nocap()
        .env("HOME", &dir)
        .env("NOCAP_DATA_DIR", &dir)
        .env("NOCAP_PORT", port.to_string())
        .output()
        .unwrap();
    let after = std::fs::read(dir.join("bots.json")).unwrap();
    let store_created = dir.join("store.json").exists();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(after.as_slice(), running);
    assert!(!store_created);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("127.0.0.1:{port}")));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("nocap running"));
}

#[test]
fn unreadable_offline_accounts_do_not_look_like_an_empty_installation() {
    let dir = std::env::temp_dir().join(format!("nocap-bad-store-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("store.json"), b"{").unwrap();
    // Reserve a port without listening so another process cannot take it between calls.
    let unused = tokio::net::TcpSocket::new_v4().unwrap();
    unused.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = unused.local_addr().unwrap().port();
    let output = nocap()
        .env("NOCAP_DATA_DIR", &dir)
        .env("NOCAP_PORT", port.to_string())
        .env("HOME", &dir)
        .args(["cook", "--bar"])
        .output()
        .unwrap();
    assert_eq!(std::fs::read(dir.join("store.json")).unwrap(), b"{");
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Could not read the saved accounts"));
}

#[test]
fn open_reports_browser_start_failure_and_help_never_starts_it() {
    let missing = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let failure = nocap().env("PATH", &missing).arg("open").output().unwrap();
    assert_eq!(failure.status.code(), Some(1));
    for cmd in ["open", "--mcp", "mcp", "skill", "version", "--version", "-V"] {
        let help = nocap().env("PATH", &missing).env("NOCAP_LANG", "ko").args([cmd, "--help"]).output().unwrap();
        assert!(help.status.success());
        assert_eq!(String::from_utf8_lossy(&help.stdout).trim(), format!("사용법: nocap {cmd}"));
        let bad = nocap().env("PATH", &missing).args([cmd, "--typo"]).output().unwrap();
        assert_eq!(bad.status.code(), Some(2));
        assert!(bad.stdout.is_empty());
    }
}

#[test]
fn closed_pipes_do_not_panic_or_hide_usage_errors() {
    fn closed_pipe() -> Stdio {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        writer.into()
    }
    let out = nocap().arg("skill").stdout(closed_pipe()).output().unwrap();
    assert_eq!(out.status.code(), Some(141));
    assert!(out.stderr.is_empty());
    let bad = nocap().arg("--typo").stderr(closed_pipe()).output().unwrap();
    assert_eq!(bad.status.code(), Some(2));
    let lost = mcp_pipe(closed_pipe(), PING);
    assert_eq!(lost.status.code(), Some(141));
    assert!(lost.stderr.is_empty());
}

const PING: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n";

fn mcp_pipe(stdout: Stdio, input: &[u8]) -> std::process::Output {
    use std::io::Write as _;
    let mut child = nocap().arg("--mcp").stdin(Stdio::piped()).stdout(stdout).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn mcp_replies_to_the_next_line_after_invalid_utf8() {
    let out = mcp_pipe(Stdio::piped(), &[b"\xff\n".as_slice(), PING].concat());
    assert!(out.status.success());
    let replies: Vec<serde_json::Value> = String::from_utf8(out.stdout).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["id"], 7);
    assert_eq!(replies[1]["result"], serde_json::json!({}));
}
