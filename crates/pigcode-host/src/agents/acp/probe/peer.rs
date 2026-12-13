//! Run an ACP peer as a child of the real probe using the same test binary.
//! A fresh interpreter on a busy Windows runner can exhaust the handshake budget
//! before a Python fixture executes its first line.
use super::AcpProbeCommand;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const PEER_MODE: &str = "PIGCODE_TEST_ACP_PROBE_PEER";

// libtest names omit the crate prefix. Select only the peer entry point so a
// child cannot accidentally start another copy of the parent tests.
pub(super) fn command(dir: &Path, mode: &str) -> AcpProbeCommand {
    let (_, module) = module_path!().split_once("::").expect("test module");
    AcpProbeCommand {
        command: std::env::current_exe()
            .expect("test executable")
            .into_os_string()
            .into_string()
            .expect("UTF-8 test executable path"),
        args: vec![
            "--exact".into(),
            format!("{module}::stdio_peer"),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ],
        cwd: Some(dir.to_owned()),
        env: BTreeMap::from([(PEER_MODE.into(), mode.to_owned())]),
        timeout: Some(Duration::from_secs(20)),
        ..Default::default()
    }
}

#[test]
#[ignore = "subprocess entry point for the ACP probe tests"]
fn stdio_peer() {
    use std::io::Write;
    let Ok(mode) = std::env::var(PEER_MODE) else {
        // An explicit --include-ignored run must never wait on the terminal.
        return;
    };
    #[cfg(not(unix))]
    if mode == "grandchild" {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    if mode == "crash_stderr" {
        let mut stderr = io::stderr().lock();
        // Write more than the 4 KiB ring size and a split-prone UTF-8 prefix.
        writeln!(stderr, "PREFIX-{}", "日志填充".repeat(600)).unwrap();
        writeln!(stderr, "FINAL_CRASH_MARKER: invalid api token").unwrap();
        stderr.flush().unwrap();
        std::process::exit(2);
    }

    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    let msg: Value = serde_json::from_str(&line).expect("ACP initialize request");
    assert_eq!(msg["jsonrpc"], "2.0");
    assert_eq!(msg["method"], "initialize");
    if mode == "hang" {
        let mut grandchild = grandchild_command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn probe grandchild");
        std::fs::write("gc.pid", grandchild.id().to_string()).unwrap();
        eprintln!("still booting...");
        grandchild.wait().expect("wait for grandchild");
        return;
    }

    let id = msg["id"].as_u64().expect("numeric request id");
    let mut out = io::stdout().lock();
    // Separate any libtest preamble from the first NDJSON frame.
    writeln!(out).unwrap();
    if mode == "rpc_error" {
        eprintln!("auth token missing");
        let reply = json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32000, "message": "Authentication required"}
        });
        writeln!(out, "{reply}").unwrap();
        out.flush().unwrap();
        return;
    }

    assert_eq!(mode, "ok");
    writeln!(out, "starting mock acp banner").unwrap();
    writeln!(
        out,
        "{}",
        json!({"jsonrpc":"2.0", "method":"telemetry/boot", "params":{}})
    )
    .unwrap();
    eprintln!("mock-acp initialized cleanly");
    let reply = json!({
        "jsonrpc": "2.0", "id": id,
        "result": {
            "protocolVersion": 1,
            "agentInfo": {"name":"Mock ACP Agent","version":"2.3.4"},
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {"resume": {}},
                "mcpCapabilities": {"http": true,"sse": true},
                "promptCapabilities": {"image": true}
            },
            "authMethods": [
                {"id":"api-key","name":"API Key","description":"Set MOCK_API_KEY"},
                {"id":"oauth","name":"Browser OAuth"}
            ]
        }
    });
    writeln!(out, "{reply}").unwrap();
    out.flush().unwrap();
}

#[cfg(unix)]
fn grandchild_command() -> Command {
    // Exercise escalation after the initial graceful group shutdown.
    let mut process = Command::new("/bin/sh");
    process.args(["-c", "trap '' TERM; exec /bin/sleep 60"]);
    process
}

#[cfg(not(unix))]
fn grandchild_command() -> Command {
    let spec = command(Path::new("."), "grandchild");
    let mut process = Command::new(spec.command);
    process.args(spec.args).envs(spec.env);
    process
}
