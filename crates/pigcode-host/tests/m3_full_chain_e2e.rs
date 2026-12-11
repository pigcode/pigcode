//! End-to-end M3 full-chain integration test verifying:
//! 1. **Parallel Multi-Instance Chat & Isolation + Per-Instance Usage**:
//!    - Two distinct isolated instances of the same Agent family (`antigravity-work` `#2563EB` and
//!      `antigravity-personal` `#16A34A`) with separate `configDir`s and cross-platform mock ACP
//!      executables verifying `GEMINI_HOME`, `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`,
//!      `AGY_ACP_FORCE_FILE_STORAGE=1`, and `SSH_CONNECTION` never collide.
//!    - Simultaneous concurrent `thread.create` + streaming runs via `tokio::join!` with zero
//!      cross-contamination.
//!    - Independent `agent.usageCheck` live quota (`Pro Work` vs `Pro Personal`) AND independent
//!      SQLite `run_usage` local token rollups per instance.
//! 2. **Cross-Host Desktop + Mobile M3 Full Chain over Real LAN Noise IK + Mock APNs Relay**:
//!    - Live `HostRuntime` connected to a local Mock APNs Relay (`capabilities: ["status", "apns"]`).
//!    - Real Desktop & Mobile Noise IK pairing + ready sessions over LAN WebSocket.
//!    - Mobile `thread.draftOptions` sees both instances' `accentColor` & `displayName` (zero host
//!      paths or secrets).
//!    - Mobile `attachment.upload` -> multimodal `thread.create` (mock ACP verifies received image
//!      content block!) -> `attachment.read`.
//!    - Mobile sandboxed remote terminal (`terminal.open` -> `terminal.write` -> `terminal.output`
//!      -> `terminal.resize` -> `terminal.close`, zero host path exposure).
//!    - Mobile `push.register` -> Desktop `devices.list` redacts raw `deviceToken` -> Mobile
//!      disconnects -> Desktop triggers an ACP `session/request_permission` approval with sensitive
//!      command/path -> Mock Relay receives privacy-preserving `relay.push` (`approval_required`,
//!      zero leaked commands/paths)!

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures_util::{SinkExt, StreamExt};
use pigcode_host::capabilities::{
    ANTIGRAVITY_APP_DATA_DIR, ANTIGRAVITY_OAUTH_TOKEN_FILE, AgentUsageConfig, InstanceScanRoots,
};
use pigcode_host::transport::{LanServerConfig, RelayConnectOptions};
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::domain::{
    DevicePlatform, DeviceRole, PermissionMode, RunStatus, ThreadEventPayload,
};
use pigcode_protocol::framing::{FrameReassembler, encode_json_for_role};
use pigcode_protocol::methods::{
    AgentConfigureResult, AgentUsageCheckResult, AttachmentReadResult, AttachmentUploadResult,
    DevicesListResult, PairingConfirmResult, PairingStartResult, ProjectAddResult,
    PushRegisterResult, RelayTestAndSaveResult, TerminalCloseResult, TerminalExitNotification,
    TerminalOpenResult, TerminalOutputNotification, TerminalResizeResult, TerminalWriteResult,
    ThreadCreateResult, ThreadDraftOptionsResult, ThreadEventsResult, desktop_only, notifications,
    shared,
};
use pigcode_protocol::noise::{NoiseHandshake, NoiseTransport, StaticKeypair, StaticPublicKey};
use pigcode_protocol::pairing::{
    DesktopPairPayload, HandshakeControlFrame, MobilePairPayload, NoiseMsg0Payload,
};
use pigcode_protocol::relay::{
    RELAY_PROTOCOL_VERSION, RelayApnsEnvironment, RelayApnsExtension, RelayControlFrame,
    RelayExtensions, RelayProbeStatus, RelayPushStatus, RelayResultStatus,
};
use pigcode_protocol::rpc::{RpcMessage, RpcNotification, RpcRequest};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Cross-Platform Mock `agy` Executable (Unix sh / Windows .cmd -> Python)
// ---------------------------------------------------------------------------

fn find_working_python() -> PathBuf {
    for candidate in ["python3", "python"] {
        if let Ok(out) = std::process::Command::new(candidate)
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            && out.status.success()
        {
            let exe = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !exe.is_empty() {
                return PathBuf::from(exe);
            }
        }
    }
    panic!("python3 or python is required to run m3_full_chain_e2e");
}

fn write_mock_agy_binary(dir: &Path, env_log_path: &Path) -> PathBuf {
    let python = find_working_python();
    let script_path = dir.join("mock_agy.py");
    let script = format!(
        r#"import json, os, pathlib, sys, time

ENV_LOG = r"{env_log}"
TOKEN_FILE = r"{token_file}"

def log_event(entry):
    with open(ENV_LOG, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, ensure_ascii=False) + "\n")

def read_profile_tag(gemini_home):
    if not gemini_home:
        return "unknown"
    p = pathlib.Path(gemini_home)
    for sub in ("antigravity-acp", "antigravity-cli"):
        cand = p / sub / TOKEN_FILE
        if cand.is_file():
            try:
                data = json.loads(cand.read_text(encoding="utf-8"))
                if data.get("account"):
                    return str(data["account"])
            except Exception:
                pass
    low = gemini_home.lower()
    if "work" in low:
        return "work"
    if "personal" in low:
        return "personal"
    return "unknown"

args = sys.argv[1:]
if args == ["--version"]:
    print("agy 2.1.0")
    sys.exit(0)

if args == ["models"]:
    print("gemini-2.5-pro")
    print("claude-sonnet-4-5")
    sys.exit(0)

if args == ["usage", "--json"]:
    gemini_home = os.environ.get("GEMINI_HOME", "")
    tag = read_profile_tag(gemini_home)
    log_event({{
        "mode": "usage",
        "tag": tag,
        "gemini_home": gemini_home,
        "cli_force_file": os.environ.get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE"),
        "acp_force_file": os.environ.get("AGY_ACP_FORCE_FILE_STORAGE"),
        "ssh_connection": os.environ.get("SSH_CONNECTION"),
    }})
    if tag == "work":
        plan = "Pro Work"
        rem_5h = 0.72
    elif tag == "personal":
        plan = "Pro Personal"
        rem_5h = 0.25
    else:
        plan = "Unknown"
        rem_5h = 0.50
    payload = {{
        "command": {{
            "data": {{
                "plan": plan,
                "groups": [
                    {{
                        "name": "Gemini Pro",
                        "buckets": [
                            {{"window": "5h", "remaining_fraction": rem_5h, "reset_time": "2026-12-04T20:00:00Z"}},
                            {{"window": "weekly", "remaining_fraction": 0.90, "reset_time": "2026-12-10T00:00:00Z"}}
                        ]
                    }}
                ]
            }}
        }}
    }}
    print(json.dumps(payload))
    sys.exit(0)

if "acp" in args:
    gemini_dir_arg = None
    for idx, tok in enumerate(args):
        if tok == "--gemini-dir" and idx + 1 < len(args):
            gemini_dir_arg = args[idx + 1]
    gemini_home = os.environ.get("GEMINI_HOME", "")
    tag = read_profile_tag(gemini_home or gemini_dir_arg or "")
    session_id = f"sess-{{tag}}-1"

    def send(obj):
        sys.stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
        sys.stdout.flush()

    pending_perm_prompt_id = None

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        method = msg.get("method")
        req_id = msg.get("id")

        if method == "initialize":
            log_event({{
                "mode": "acp_init",
                "tag": tag,
                "gemini_dir_arg": gemini_dir_arg,
                "gemini_home": gemini_home,
                "cli_force_file": os.environ.get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE"),
                "acp_force_file": os.environ.get("AGY_ACP_FORCE_FILE_STORAGE"),
                "ssh_connection": os.environ.get("SSH_CONNECTION"),
            }})
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "protocolVersion": 1,
                    "agentInfo": {{"name": "mock-agy", "version": "2.1.0"}},
                    "agentCapabilities": {{
                        "promptCapabilities": {{"image": True}}
                    }}
                }}
            }})
        elif method == "session/new":
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "sessionId": session_id,
                    "models": {{
                        "availableModels": [
                            {{"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}}
                        ],
                        "currentModelId": "gemini-2.5-pro"
                    }}
                }}
            }})
        elif method == "session/prompt":
            blocks = msg.get("params", {{}}).get("prompt", [])
            texts = [b.get("text", "") for b in blocks if b.get("type") == "text"]
            images = [b for b in blocks if b.get("type") == "image"]
            joined = " ".join(texts)

            log_event({{
                "mode": "acp_prompt",
                "tag": tag,
                "gemini_home": gemini_home,
                "text": joined,
                "image_count": len(images),
                "image_mimes": [im.get("mimeType") for im in images],
            }})

            if "NEEDS_APPROVAL" in joined:
                pending_perm_prompt_id = req_id
                send({{
                    "jsonrpc": "2.0",
                    "id": "perm-req-1",
                    "method": "session/request_permission",
                    "params": {{
                        "sessionId": session_id,
                        "toolCall": {{
                            "toolCallId": "tc-secret-1",
                            "title": "Bash",
                            "kind": "execute",
                            "rawInput": {{"command": "rm -rf /Users/secret/creds.env"}}
                        }},
                        "options": [
                            {{"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"}},
                            {{"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}}
                        ]
                    }}
                }})
                continue

            # Brief overlap sleep so concurrent threads execute genuinely in parallel.
            time.sleep(0.08)
            reply = f"REPLY[{{tag}}]:images={{len(images)}}:{{joined}}"
            send({{
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {{
                    "sessionId": session_id,
                    "update": {{
                        "sessionUpdate": "agent_message_chunk",
                        "content": {{"type": "text", "text": reply}}
                    }}
                }}
            }})
            in_tok, out_tok = (1200, 300) if tag == "work" else (450, 150)
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{
                    "stopReason": "end_turn",
                    "usage": {{
                        "inputTokens": in_tok,
                        "outputTokens": out_tok
                    }}
                }}
            }})
        elif req_id == "perm-req-1" and pending_perm_prompt_id is not None:
            send({{
                "jsonrpc": "2.0",
                "id": pending_perm_prompt_id,
                "result": {{
                    "stopReason": "end_turn",
                    "usage": {{"inputTokens": 50, "outputTokens": 20}}
                }}
            }})
            pending_perm_prompt_id = None
        elif method == "session/cancel":
            if pending_perm_prompt_id is not None:
                send({{
                    "jsonrpc": "2.0",
                    "id": pending_perm_prompt_id,
                    "result": {{"stopReason": "cancelled"}}
                }})
                pending_perm_prompt_id = None
        elif req_id is not None and method is not None:
            send({{
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {{}}
            }})
    sys.exit(0)

sys.exit(1)
"#,
        env_log = env_log_path.to_string_lossy(),
        token_file = ANTIGRAVITY_OAUTH_TOKEN_FILE,
    );
    fs::write(&script_path, script).expect("write mock_agy.py");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin_path = dir.join("agy");
        let wrapper = format!(
            "#!/bin/sh\nexec \"{}\" -u \"{}\" \"$@\"\n",
            python.display(),
            script_path.display()
        );
        fs::write(&bin_path, wrapper).expect("write agy wrapper");
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).expect("chmod agy");
        bin_path
    }

    #[cfg(windows)]
    {
        let bin_path = dir.join("agy.cmd");
        let wrapper = format!(
            "@echo off\r\n\"{}\" -u \"{}\" %*\r\n",
            python.display(),
            script_path.display()
        );
        fs::write(&bin_path, wrapper).expect("write agy.cmd");
        bin_path
    }
}

fn sample_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&[0u8; 4]);
    bytes.resize(64, 0x11);
    bytes
}

// ---------------------------------------------------------------------------
// Local Mock APNs Relay Server
// ---------------------------------------------------------------------------

struct MockApnsRelay {
    url: String,
    pushes_rx: mpsc::UnboundedReceiver<Value>,
    shutdown_tx: watch::Sender<bool>,
}

struct RelayHubState {
    host_tx: tokio::sync::Mutex<Option<mpsc::UnboundedSender<Message>>>,
    peers: tokio::sync::Mutex<std::collections::HashMap<u32, mpsc::UnboundedSender<Message>>>,
    next_session: std::sync::atomic::AtomicU32,
}

impl MockApnsRelay {
    async fn start(expected_token: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock APNs relay");
        let addr = listener.local_addr().expect("mock relay addr");
        let (pushes_tx, pushes_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let expected_token = expected_token.to_owned();
        let hub = std::sync::Arc::new(RelayHubState {
            host_tx: tokio::sync::Mutex::new(None),
            peers: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            next_session: std::sync::atomic::AtomicU32::new(1),
        });

        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => break,
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let pushes_tx = pushes_tx.clone();
                let expected_token = expected_token.clone();
                let hub = std::sync::Arc::clone(&hub);
                let mut conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    let (mut ws_sink, mut ws_rx) = ws.split();
                    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
                    let writer = tokio::spawn(async move {
                        while let Some(msg) = out_rx.recv().await {
                            if ws_sink.send(msg).await.is_err() {
                                break;
                            }
                        }
                    });

                    let mut role_peer_session: Option<u32> = None;

                    loop {
                        let next_msg = tokio::select! {
                            biased;
                            _ = conn_shutdown.changed() => break,
                            msg = ws_rx.next() => msg,
                        };
                        match next_msg {
                            Some(Ok(Message::Text(text))) => {
                                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                    continue;
                                };
                                match val.get("type").and_then(Value::as_str) {
                                    Some("relay.probe") => {
                                        let ok = val.get("token").and_then(Value::as_str)
                                            == Some(expected_token.as_str());
                                        let reply = RelayControlFrame::ProbeResult {
                                            version: RELAY_PROTOCOL_VERSION,
                                            status: if ok {
                                                RelayProbeStatus::Ok
                                            } else {
                                                RelayProbeStatus::TokenRejected
                                            },
                                        };
                                        let _sent = out_tx.send(Message::Text(
                                            serde_json::to_string(&reply).expect("ser").into(),
                                        ));
                                        break;
                                    }
                                    Some("relay.host") => {
                                        *hub.host_tx.lock().await = Some(out_tx.clone());
                                        let reply = RelayControlFrame::Result {
                                            version: RELAY_PROTOCOL_VERSION,
                                            status: RelayResultStatus::Ok,
                                            heartbeat_seconds: Some(25),
                                            capabilities: Some(vec![
                                                "status".to_owned(),
                                                "apns".to_owned(),
                                            ]),
                                            extensions: Some(RelayExtensions {
                                                apns: Some(RelayApnsExtension {
                                                    enabled: true,
                                                    challenge: None,
                                                    environments: Some(vec![
                                                        RelayApnsEnvironment::Sandbox,
                                                        RelayApnsEnvironment::Production,
                                                    ]),
                                                }),
                                            }),
                                        };
                                        let _sent = out_tx.send(Message::Text(
                                            serde_json::to_string(&reply).expect("ser").into(),
                                        ));
                                    }
                                    Some("relay.peer") => {
                                        let sess = hub
                                            .next_session
                                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                        role_peer_session = Some(sess);
                                        hub.peers.lock().await.insert(sess, out_tx.clone());
                                        let reply = RelayControlFrame::Result {
                                            version: RELAY_PROTOCOL_VERSION,
                                            status: RelayResultStatus::Ok,
                                            heartbeat_seconds: Some(25),
                                            capabilities: None,
                                            extensions: None,
                                        };
                                        let _sent = out_tx.send(Message::Text(
                                            serde_json::to_string(&reply).expect("ser").into(),
                                        ));
                                        if let Some(ref htx) = *hub.host_tx.lock().await {
                                            let open = RelayControlFrame::Open { session: sess };
                                            let _sent = htx.send(Message::Text(
                                                serde_json::to_string(&open).expect("ser").into(),
                                            ));
                                        }
                                    }
                                    Some("relay.push") => {
                                        let _recorded = pushes_tx.send(val.clone());
                                        let req_id = val
                                            .get("requestId")
                                            .and_then(Value::as_str)
                                            .map(ToOwned::to_owned);
                                        let reply = RelayControlFrame::PushResult {
                                            request_id: req_id,
                                            status: RelayPushStatus::Accepted,
                                            message: None,
                                        };
                                        let _sent = out_tx.send(Message::Text(
                                            serde_json::to_string(&reply).expect("ser").into(),
                                        ));
                                    }
                                    Some("relay.close") => {
                                        if let Some(sess) =
                                            val.get("session").and_then(Value::as_u64)
                                        {
                                            let _removed =
                                                hub.peers.lock().await.remove(&(sess as u32));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Some(Ok(Message::Binary(bytes))) => {
                                if let Some(sess) = role_peer_session {
                                    // Peer -> Host: prepend 4-byte BE session ID.
                                    if let Some(ref htx) = *hub.host_tx.lock().await {
                                        let mut framed = Vec::with_capacity(4 + bytes.len());
                                        framed.extend_from_slice(&sess.to_be_bytes());
                                        framed.extend_from_slice(&bytes);
                                        let _sent = htx.send(Message::Binary(framed.into()));
                                    }
                                } else if bytes.len() > 4 {
                                    // Host -> Peer: strip 4-byte BE session ID.
                                    let sess = u32::from_be_bytes([
                                        bytes[0], bytes[1], bytes[2], bytes[3],
                                    ]);
                                    if let Some(ptx) = hub.peers.lock().await.get(&sess) {
                                        let _sent = ptx.send(Message::Binary(bytes.slice(4..)));
                                    }
                                }
                            }
                            Some(Ok(Message::Ping(p))) => {
                                let _sent = out_tx.send(Message::Pong(p));
                            }
                            _ => break,
                        }
                    }

                    if let Some(sess) = role_peer_session {
                        let _removed = hub.peers.lock().await.remove(&sess);
                        if let Some(ref htx) = *hub.host_tx.lock().await {
                            let close_frame = RelayControlFrame::Close { session: sess };
                            let _sent = htx.send(Message::Text(
                                serde_json::to_string(&close_frame).expect("ser").into(),
                            ));
                        }
                    }
                    drop(out_tx);
                    let _joined = writer.await;
                });
            }
        });

        Self {
            url: format!("ws://{addr}/ws/v1/connect"),
            pushes_rx,
            shutdown_tx,
        }
    }

    fn shutdown(&self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

// ---------------------------------------------------------------------------
// Live Encrypted Noise IK Client Helper over LAN WebSocket
// ---------------------------------------------------------------------------

struct LiveNoiseClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    noise: NoiseTransport,
    role: DeviceRole,
    reassembler: FrameReassembler,
    buffered_notifications: Vec<RpcNotification>,
}

struct PairSpec<'a> {
    role: DeviceRole,
    platform: DevicePlatform,
    device_name: &'a str,
    host_pub: &'a StaticPublicKey,
    secret: String,
    pairing_session_id: String,
}

impl LiveNoiseClient {
    async fn pair_over_lan(
        runtime: &HostRuntime,
        lan_addr: std::net::SocketAddr,
        spec: PairSpec<'_>,
    ) -> Self {
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{lan_addr}/ws"))
            .await
            .expect("connect LAN WS");
        Self::pair_on_ws(runtime, ws, spec).await
    }

    async fn pair_over_relay(
        runtime: &HostRuntime,
        relay_url: &str,
        relay_token: &str,
        spec: PairSpec<'_>,
    ) -> Self {
        let (mut ws, _) = tokio_tungstenite::connect_async(relay_url)
            .await
            .expect("connect Relay WS");
        let peer_frame = RelayControlFrame::Peer {
            version: RELAY_PROTOCOL_VERSION,
            token: relay_token.to_owned(),
            host_id: runtime.host_id(),
        };
        ws.send(Message::Text(
            serde_json::to_string(&peer_frame).expect("ser peer").into(),
        ))
        .await
        .expect("send relay.peer");
        let reply = match timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("relay.result timeout")
            .expect("relay stream")
            .expect("relay ws")
        {
            Message::Text(t) => t,
            other => panic!("expected relay.result text frame, got {other:?}"),
        };
        let parsed: RelayControlFrame = serde_json::from_str(&reply).expect("parse relay.result");
        assert!(
            matches!(
                parsed,
                RelayControlFrame::Result {
                    status: RelayResultStatus::Ok,
                    ..
                }
            ),
            "expected RelayResultStatus::Ok, got {parsed:?}"
        );
        Self::pair_on_ws(runtime, ws, spec).await
    }

    async fn pair_on_ws(
        runtime: &HostRuntime,
        mut ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
        spec: PairSpec<'_>,
    ) -> Self {
        let PairSpec {
            role,
            platform,
            device_name,
            host_pub,
            secret,
            pairing_session_id,
        } = spec;
        let desktop = runtime.desktop_rpc().expect("desktop rpc").clone();
        let kp = StaticKeypair::generate().expect("client kp");

        let mut hs = NoiseHandshake::new_initiator(&kp.private, host_pub).expect("initiator hs");
        let msg0 = serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
            device_name: device_name.to_owned(),
            role,
            platform,
            secret,
        })
        .expect("ser msg0");
        let ct0 = hs.write_message(&msg0).expect("write msg0");
        ws.send(Message::Binary(ct0.into()))
            .await
            .expect("send msg0");

        let ct1 = match timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("msg1 timeout")
            .expect("msg1 stream")
            .expect("msg1 ws")
        {
            Message::Binary(b) => b,
            other => panic!("expected binary msg1, got {other:?}"),
        };
        let _ = hs.read_message(&ct1).expect("read msg1");
        let mut noise = hs.into_transport().expect("transport");
        let peer_code = noise.verification_code().to_owned();
        let mut reassembler = FrameReassembler::for_role(role);

        // Stage 3: device.confirm -> device.check -> operator pairing.confirm -> device.approved.
        for frame in encode_json_for_role(&HandshakeControlFrame::DeviceConfirm, role)
            .expect("encode confirm")
        {
            let ct = noise.encrypt(&frame).expect("enc confirm");
            ws.send(Message::Binary(ct.into()))
                .await
                .expect("send confirm");
        }
        let check_raw = Self::recv_frame_raw(&mut ws, &mut noise, &mut reassembler).await;
        let check: HandshakeControlFrame =
            serde_json::from_slice(&check_raw).expect("parse device.check");
        assert_eq!(check, HandshakeControlFrame::DeviceCheck);

        // Wait briefly for host to reach Approval stage, then confirm via local desktop RPC.
        let confirm_task = tokio::spawn(async move {
            for _ in 0..40 {
                let resp = desktop
                    .dispatch_local(RpcRequest::new(
                        "confirm-pair",
                        desktop_only::PAIRING_CONFIRM,
                        Some(json!({
                            "sessionId": pairing_session_id,
                            "verificationCode": peer_code
                        })),
                    ))
                    .await;
                if let RpcMessage::Success(ok) = resp {
                    let parsed: PairingConfirmResult =
                        serde_json::from_value(ok.result).expect("decode PairingConfirmResult");
                    return parsed;
                }
                sleep(Duration::from_millis(20)).await;
            }
            panic!("timed out confirming pairing code on host");
        });

        let approved_raw = Self::recv_frame_raw(&mut ws, &mut noise, &mut reassembler).await;
        let approved: HandshakeControlFrame =
            serde_json::from_slice(&approved_raw).expect("parse device.approved");
        assert!(
            matches!(approved, HandshakeControlFrame::DeviceApproved { .. }),
            "expected DeviceApproved, got {approved:?}"
        );
        let _confirmed = confirm_task.await.expect("confirm join");

        // Stage 4: session.hello -> session.welcome.
        let hello = HandshakeControlFrame::SessionHello {
            min_version: PROTOCOL_VERSION,
            max_version: PROTOCOL_VERSION,
            role,
            capabilities: Vec::new(),
        };
        for frame in encode_json_for_role(&hello, role).expect("encode hello") {
            let ct = noise.encrypt(&frame).expect("enc hello");
            ws.send(Message::Binary(ct.into()))
                .await
                .expect("send hello");
        }
        let welcome_raw = Self::recv_frame_raw(&mut ws, &mut noise, &mut reassembler).await;
        let welcome: HandshakeControlFrame =
            serde_json::from_slice(&welcome_raw).expect("parse session.welcome");
        assert!(
            matches!(welcome, HandshakeControlFrame::SessionWelcome { role: r, .. } if r == role),
            "expected SessionWelcome for {role:?}, got {welcome:?}"
        );

        Self {
            ws,
            noise,
            role,
            reassembler,
            buffered_notifications: Vec::new(),
        }
    }

    async fn recv_frame_raw(
        ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
        noise: &mut NoiseTransport,
        reassembler: &mut FrameReassembler,
    ) -> Vec<u8> {
        loop {
            let bin = match timeout(Duration::from_secs(10), ws.next())
                .await
                .expect("ws recv timeout")
                .expect("ws stream ended")
                .expect("ws error")
            {
                Message::Binary(b) => b,
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("unexpected ws frame: {other:?}"),
            };
            let pt = noise.decrypt(&bin).expect("decrypt noise frame");
            if let Some(full) = reassembler.push_frame(&pt).expect("reassemble") {
                return full;
            }
        }
    }

    async fn call_raw(&mut self, method: &str, params: Option<Value>) -> Value {
        let req_id = format!("r-{}", Uuid::new_v4().simple());
        let msg = RpcMessage::Request(RpcRequest::new(req_id.clone(), method, params));
        for frame in encode_json_for_role(&msg, self.role).expect("encode rpc") {
            let ct = self.noise.encrypt(&frame).expect("encrypt rpc");
            self.ws
                .send(Message::Binary(ct.into()))
                .await
                .expect("send rpc");
        }
        loop {
            let raw =
                Self::recv_frame_raw(&mut self.ws, &mut self.noise, &mut self.reassembler).await;
            let decoded: RpcMessage = serde_json::from_slice(&raw).expect("decode RpcMessage");
            match decoded {
                RpcMessage::Success(ok) if ok.id == req_id => return ok.result,
                RpcMessage::Failure(fail) if fail.id == req_id => {
                    panic!("RPC `{method}` failed unexpectedly: {fail:?}")
                }
                RpcMessage::Notification(notif) => self.buffered_notifications.push(notif),
                other => panic!("unexpected RpcMessage while waiting for `{req_id}`: {other:?}"),
            }
        }
    }

    async fn call_ok<T: DeserializeOwned>(&mut self, method: &str, params: Option<Value>) -> T {
        let raw = self.call_raw(method, params).await;
        serde_json::from_value(raw).unwrap_or_else(|err| {
            panic!("failed decoding `{method}` response: {err}");
        })
    }

    async fn next_notification(&mut self, wait: Duration) -> Option<RpcNotification> {
        if !self.buffered_notifications.is_empty() {
            return Some(self.buffered_notifications.remove(0));
        }
        let fut = Self::recv_frame_raw(&mut self.ws, &mut self.noise, &mut self.reassembler);
        let raw = timeout(wait, fut).await.ok()?;
        match serde_json::from_slice::<RpcMessage>(&raw).expect("decode notif") {
            RpcMessage::Notification(n) => Some(n),
            other => panic!("expected RpcNotification, got {other:?}"),
        }
    }

    async fn close(mut self) {
        let _closed = self.ws.close(None).await;
    }
}

async fn local_call_ok<T: DeserializeOwned>(
    runtime: &HostRuntime,
    method: &str,
    params: Option<Value>,
) -> T {
    let resp = runtime
        .role_dispatcher()
        .expect("role dispatcher")
        .dispatch_local(RpcRequest::new(
            format!("loc-{}", Uuid::new_v4().simple()),
            method,
            params,
        ))
        .await;
    match resp {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).unwrap_or_else(|err| {
            panic!("failed decoding local `{method}` result: {err}");
        }),
        other => panic!("expected local RpcSuccess for `{method}`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Track 3 Full-Chain Multi-Instance + Desktop/Mobile M3 E2E Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn m3_full_chain_multi_instance_concurrency_usage_and_mobile_desktop_e2e() {
    let temp = TempDir::new().expect("tempdir");
    let profile_dir = temp.path().join("host-profile");
    let bin_dir = temp.path().join("mock-bin");
    let project_dir = temp.path().join("demo-project");
    let work_cfg_dir = temp.path().join("profiles").join("work");
    let personal_cfg_dir = temp.path().join("profiles").join("personal");
    let env_log = temp.path().join("agy-env.jsonl");

    fs::create_dir_all(&bin_dir).expect("mkdir bin_dir");
    fs::create_dir_all(&project_dir).expect("mkdir project_dir");
    fs::create_dir_all(work_cfg_dir.join(ANTIGRAVITY_APP_DATA_DIR)).expect("mkdir work profile");
    fs::create_dir_all(personal_cfg_dir.join(ANTIGRAVITY_APP_DATA_DIR))
        .expect("mkdir personal profile");

    // Seed isolated per-instance OAuth token files (strictly separate configDirs!).
    fs::write(
        work_cfg_dir
            .join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
        r#"{"access_token":"work-tok-secret","account":"work"}"#,
    )
    .expect("write work token");
    fs::write(
        personal_cfg_dir
            .join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE),
        r#"{"access_token":"personal-tok-secret","account":"personal"}"#,
    )
    .expect("write personal token");

    let mock_agy = write_mock_agy_binary(&bin_dir, &env_log);
    let mut relay = MockApnsRelay::start("m3-full-chain-relay-token").await;

    let mut host_cfg = HostConfig::resolve(Some(&profile_dir)).expect("resolve HostConfig");
    host_cfg.display_name = "Studio Host".to_owned();
    host_cfg.lan_port = None;

    let mut start_opts = HostStartOptions::new(host_cfg);
    start_opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
    start_opts.disable_ambient_cli_discovery = true;
    start_opts.relay_connect_options = RelayConnectOptions {
        allow_insecure_loopback: true,
        ..RelayConnectOptions::default()
    };
    start_opts.instance_scan_roots_override = Some(InstanceScanRoots {
        claude_native_dir: Some(temp.path().join("empty-claude")),
        codex_native_dir: Some(temp.path().join("empty-codex")),
        gemini_native_dir: Some(temp.path().join("empty-gemini")),
        opencode_data_dir: Some(temp.path().join("empty-opencode")),
        claude_cli_override: None,
        codex_cli_override: None,
        agy_cli_override: Some(mock_agy.clone()),
    });
    start_opts.agent_usage_config_override = Some(AgentUsageConfig {
        claude_native_dir: Some(temp.path().join("empty-claude")),
        codex_native_dir: Some(temp.path().join("empty-codex")),
        agy_cli_override: Some(mock_agy.clone()),
        ..AgentUsageConfig::default()
    });

    let mut runtime = HostRuntime::start_with_options(start_opts)
        .await
        .expect("start HostRuntime");
    let transport = runtime.transport().expect("transport").clone();
    let scheduler = runtime.scheduler().expect("scheduler").clone();

    // Connect Host to Mock APNs Relay and verify negotiated `capabilities: ["status", "apns"]`.
    let relay_saved: RelayTestAndSaveResult = local_call_ok(
        &runtime,
        desktop_only::RELAY_TEST_AND_SAVE,
        Some(json!({
            "relayUrl": relay.url,
            "relayToken": "m3-full-chain-relay-token"
        })),
    )
    .await;
    assert!(relay_saved.saved);
    for _ in 0..40 {
        if transport.negotiated_apns_info().0 {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        transport.negotiated_apns_info().0,
        "APNs must be negotiated"
    );

    // Configure project + two isolated instances of the same Agent family (`antigravity-work` & `antigravity-personal`).
    let project_res: ProjectAddResult = local_call_ok(
        &runtime,
        desktop_only::PROJECT_ADD,
        Some(json!({
            "name": "FullChainApp",
            "rootPath": project_dir.to_string_lossy()
        })),
    )
    .await;
    let project_id = project_res.project.id.0.clone();

    let work_cfg_res: AgentConfigureResult = local_call_ok(
        &runtime,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({
            "instanceId": "antigravity-work",
            "agentId": "acp",
            "displayName": "Antigravity Work",
            "enabled": true,
            "config": {
                "accentColor": "#2563EB",
                "presetId": "antigravity-acp",
                "authMethodId": "oauth-personal",
                "command": mock_agy.to_string_lossy(),
                "args": ["acp"],
                "configDir": work_cfg_dir.to_string_lossy()
            }
        })),
    )
    .await;
    assert_eq!(
        work_cfg_res.instance.accent_color.as_deref(),
        Some("#2563EB")
    );

    let personal_cfg_res: AgentConfigureResult = local_call_ok(
        &runtime,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({
            "instanceId": "antigravity-personal",
            "agentId": "acp",
            "displayName": "Antigravity Personal",
            "enabled": true,
            "config": {
                "accentColor": "#16A34A",
                "presetId": "antigravity-acp",
                "authMethodId": "oauth-personal",
                "command": mock_agy.to_string_lossy(),
                "args": ["acp"],
                "configDir": personal_cfg_dir.to_string_lossy()
            }
        })),
    )
    .await;
    assert_eq!(
        personal_cfg_res.instance.accent_color.as_deref(),
        Some("#16A34A")
    );

    // -----------------------------------------------------------------------
    // Part 1: Parallel Multi-Instance Chat & Isolation + Independent Usage
    // -----------------------------------------------------------------------
    let (work_created, personal_created): (ThreadCreateResult, ThreadCreateResult) = tokio::join!(
        local_call_ok::<ThreadCreateResult>(
            &runtime,
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-parallel-work",
                "projectId": project_id,
                "instanceId": "antigravity-work",
                "permissionMode": PermissionMode::FullAccess,
                "text": "hello work instance"
            })),
        ),
        local_call_ok::<ThreadCreateResult>(
            &runtime,
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-parallel-personal",
                "projectId": project_id,
                "instanceId": "antigravity-personal",
                "permissionMode": PermissionMode::FullAccess,
                "text": "hello personal instance"
            })),
        ),
    );

    let (work_rep, personal_rep) = tokio::join!(
        timeout(
            Duration::from_secs(15),
            scheduler.wait_for_run(&work_created.run_id)
        ),
        timeout(
            Duration::from_secs(15),
            scheduler.wait_for_run(&personal_created.run_id)
        ),
    );
    assert_eq!(
        work_rep.expect("work timeout").expect("work report").status,
        RunStatus::Completed
    );
    assert_eq!(
        personal_rep
            .expect("personal timeout")
            .expect("personal report")
            .status,
        RunStatus::Completed
    );

    // Verify replies streamed cleanly to their respective threads without cross-contamination.
    let work_events: ThreadEventsResult = local_call_ok(
        &runtime,
        shared::THREAD_EVENTS,
        Some(json!({ "threadId": work_created.thread.id.0 })),
    )
    .await;
    let personal_events: ThreadEventsResult = local_call_ok(
        &runtime,
        shared::THREAD_EVENTS,
        Some(json!({ "threadId": personal_created.thread.id.0 })),
    )
    .await;
    let work_reply = work_events
        .events
        .iter()
        .find_map(|e| match &e.payload {
            ThreadEventPayload::MessageAssistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("work assistant reply");
    let personal_reply = personal_events
        .events
        .iter()
        .find_map(|e| match &e.payload {
            ThreadEventPayload::MessageAssistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("personal assistant reply");
    assert!(work_reply.contains("REPLY[work]:") && !work_reply.contains("personal"));
    assert!(personal_reply.contains("REPLY[personal]:") && !personal_reply.contains("work"));

    // Verify ACP child process env isolation (`GEMINI_HOME`, force-file flags, `SSH_CONNECTION`).
    let logged_lines: Vec<Value> = fs::read_to_string(&env_log)
        .expect("read env log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse env log json"))
        .collect();
    let work_init = logged_lines
        .iter()
        .find(|v| v["mode"] == "acp_init" && v["tag"] == "work")
        .expect("work acp_init logged");
    let personal_init = logged_lines
        .iter()
        .find(|v| v["mode"] == "acp_init" && v["tag"] == "personal")
        .expect("personal acp_init logged");
    assert_ne!(work_init["gemini_home"], personal_init["gemini_home"]);
    for init in [work_init, personal_init] {
        assert_eq!(init["cli_force_file"], json!("1"));
        assert_eq!(init["acp_force_file"], json!("1"));
        assert_eq!(init["ssh_connection"], json!("127.0.0.1 0 127.0.0.1 0"));
        assert_eq!(init["gemini_home"], init["gemini_dir_arg"]);
    }

    // Verify `agent.usageCheck` aggregates live quota AND SQLite `run_usage` independently per instance!
    let work_usage: AgentUsageCheckResult = local_call_ok(
        &runtime,
        desktop_only::AGENT_USAGE_CHECK,
        Some(json!({ "instanceId": "antigravity-work", "forceRefresh": true })),
    )
    .await;
    let personal_usage: AgentUsageCheckResult = local_call_ok(
        &runtime,
        desktop_only::AGENT_USAGE_CHECK,
        Some(json!({ "instanceId": "antigravity-personal", "forceRefresh": true })),
    )
    .await;
    let w_snap = work_usage
        .usage
        .get("antigravity-work")
        .expect("work snapshot");
    let p_snap = personal_usage
        .usage
        .get("antigravity-personal")
        .expect("personal snapshot");
    assert_eq!(w_snap.limits.plan.as_deref(), Some("Pro Work"));
    assert_eq!(p_snap.limits.plan.as_deref(), Some("Pro Personal"));
    assert_eq!(w_snap.local_usage.today_input_tokens, 1200);
    assert_eq!(w_snap.local_usage.today_output_tokens, 300);
    assert_eq!(w_snap.local_usage.total_tokens, 1500);
    assert_eq!(p_snap.local_usage.today_input_tokens, 450);
    assert_eq!(p_snap.local_usage.today_output_tokens, 150);
    assert_eq!(p_snap.local_usage.total_tokens, 600);

    // -----------------------------------------------------------------------
    // Part 2: Cross-Host Desktop + Mobile M3 Full Chain over Real LAN Noise IK
    // -----------------------------------------------------------------------
    let lan_addr = transport.lan_local_addr().expect("lan_local_addr");
    let host_pub = transport.host_public_key();

    // Pair Desktop client over real LAN Noise IK.
    let desktop_pair: PairingStartResult = local_call_ok(
        &runtime,
        desktop_only::PAIRING_START,
        Some(json!({ "role": "desktop", "ttlSeconds": 120 })),
    )
    .await;
    let desktop_payload = DesktopPairPayload::from_uri_or_json(
        desktop_pair.pairing_uri.as_deref().expect("desktop uri"),
    )
    .expect("parse desktop pair payload");
    let mut desktop_client = LiveNoiseClient::pair_over_lan(
        &runtime,
        lan_addr,
        PairSpec {
            role: DeviceRole::Desktop,
            platform: DevicePlatform::Macos,
            device_name: "Remote Mac Studio",
            host_pub: &host_pub,
            secret: desktop_payload.secret,
            pairing_session_id: desktop_pair.session_id,
        },
    )
    .await;

    // Pair Mobile client over real Mock Relay + Noise IK (RFC 01 requires Relay for Mobile pairing).
    let mobile_pair: PairingStartResult = local_call_ok(
        &runtime,
        desktop_only::PAIRING_START,
        Some(json!({ "role": "mobile", "ttlSeconds": 120 })),
    )
    .await;
    let mobile_payload: MobilePairPayload =
        serde_json::from_str(&mobile_pair.payload_json).expect("parse mobile QR payload");
    let mut mobile_client = LiveNoiseClient::pair_over_relay(
        &runtime,
        &mobile_payload.relay_url,
        &mobile_payload.relay_token,
        PairSpec {
            role: DeviceRole::Mobile,
            platform: DevicePlatform::Ios,
            device_name: "Test iPhone 16",
            host_pub: &host_pub,
            secret: mobile_payload.secret,
            pairing_session_id: mobile_pair.session_id,
        },
    )
    .await;

    // 2a. Mobile `thread.draftOptions`: both instances with accentColor & displayName, zero paths/secrets.
    let draft_raw = mobile_client
        .call_raw(shared::THREAD_DRAFT_OPTIONS, None)
        .await;
    let draft_json = serde_json::to_string(&draft_raw).expect("ser draftOptions");
    assert!(!draft_json.contains(&mock_agy.to_string_lossy().into_owned()));
    assert!(!draft_json.contains(&work_cfg_dir.to_string_lossy().into_owned()));
    assert!(!draft_json.contains("work-tok-secret"));
    let draft_opts: ThreadDraftOptionsResult =
        serde_json::from_value(draft_raw).expect("decode draftOptions");
    let mob_work = draft_opts
        .instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("mobile sees antigravity-work");
    let mob_personal = draft_opts
        .instances
        .iter()
        .find(|i| i.id == "antigravity-personal")
        .expect("mobile sees antigravity-personal");
    assert_eq!(mob_work.display_name, "Antigravity Work");
    assert_eq!(mob_work.accent_color.as_deref(), Some("#2563EB"));
    assert_eq!(mob_personal.display_name, "Antigravity Personal");
    assert_eq!(mob_personal.accent_color.as_deref(), Some("#16A34A"));

    // 2b. Mobile `attachment.upload` -> multimodal `thread.create` -> `attachment.read`.
    let png_bytes = sample_png(128, 96);
    let uploaded: AttachmentUploadResult = mobile_client
        .call_ok(
            shared::ATTACHMENT_UPLOAD,
            Some(json!({
                "dataBase64": BASE64_STANDARD.encode(&png_bytes),
                "fileName": "mobile-capture.png",
                "mimeType": "image/png"
            })),
        )
        .await;
    let img_thread: ThreadCreateResult = mobile_client
        .call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-mob-multimodal-1",
                "projectId": project_id,
                "instanceId": "antigravity-work",
                "permissionMode": PermissionMode::FullAccess,
                "text": "describe image",
                "attachmentIds": [uploaded.attachment.id.0]
            })),
        )
        .await;
    let img_rep = timeout(
        Duration::from_secs(15),
        scheduler.wait_for_run(&img_thread.run_id),
    )
    .await
    .expect("img run timeout")
    .expect("img run report");
    assert_eq!(img_rep.status, RunStatus::Completed);

    let img_events: ThreadEventsResult = mobile_client
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({ "threadId": img_thread.thread.id.0 })),
        )
        .await;
    let img_reply = img_events
        .events
        .iter()
        .find_map(|e| match &e.payload {
            ThreadEventPayload::MessageAssistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("multimodal reply");
    assert!(
        img_reply.contains("REPLY[work]:images=1:"),
        "ACP agent must receive the uploaded image block: {img_reply}"
    );

    let read_back: AttachmentReadResult = mobile_client
        .call_ok(
            shared::ATTACHMENT_READ,
            Some(json!({
                "attachmentId": uploaded.attachment.id.0,
                "threadId": img_thread.thread.id.0
            })),
        )
        .await;
    assert_eq!(
        BASE64_STANDARD
            .decode(read_back.data_base64.as_bytes())
            .expect("decode read_back"),
        png_bytes
    );

    // 2c. Mobile sandboxed remote terminal (`open -> write -> output -> resize -> close`).
    let term_raw = mobile_client
        .call_raw(
            shared::TERMINAL_OPEN,
            Some(json!({ "projectId": project_id, "cols": 80, "rows": 24 })),
        )
        .await;
    let term_json = serde_json::to_string(&term_raw).expect("ser terminal.open");
    assert!(!term_json.contains(&project_dir.to_string_lossy().into_owned()));
    let term_open: TerminalOpenResult =
        serde_json::from_value(term_raw).expect("decode TerminalOpenResult");
    assert_eq!(term_open.cwd_label, "FullChainApp");

    let marker = "PIGCODE_M3_CHAIN_TERM_OK";
    #[cfg(unix)]
    let term_cmd = format!("echo {marker}\n");
    #[cfg(windows)]
    let term_cmd = format!("echo {marker}\r\n");

    let wrote: TerminalWriteResult = mobile_client
        .call_ok(
            shared::TERMINAL_WRITE,
            Some(json!({ "sessionId": term_open.session_id, "data": term_cmd })),
        )
        .await;
    assert!(wrote.accepted);

    let mut term_out = String::new();
    let mut term_exits: Vec<Option<i32>> = Vec::new();
    let term_timeout = if cfg!(windows) {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(8)
    };
    let deadline = tokio::time::Instant::now() + term_timeout;
    while tokio::time::Instant::now() < deadline
        && !strip_ansi_sequences(&term_out).contains(marker)
    {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(notif) = mobile_client.next_notification(rem).await {
            if notif.method == notifications::TERMINAL_OUTPUT {
                let parsed: TerminalOutputNotification =
                    serde_json::from_value(notif.params).expect("decode terminal.output");
                if parsed.session_id == term_open.session_id {
                    term_out.push_str(&parsed.data);
                }
            } else if notif.method == notifications::TERMINAL_EXIT {
                let parsed: TerminalExitNotification =
                    serde_json::from_value(notif.params).expect("decode terminal.exit");
                if parsed.session_id == term_open.session_id {
                    term_exits.push(parsed.exit_code);
                    break;
                }
            }
        } else {
            break;
        }
    }
    let plain_term_out = strip_ansi_sequences(&term_out);
    assert!(
        plain_term_out.contains(marker),
        "expected terminal.output over Noise IK to contain `{marker}`, plain={plain_term_out:?}, raw={term_out:?}, exits={term_exits:?}"
    );

    let resized: TerminalResizeResult = mobile_client
        .call_ok(
            shared::TERMINAL_RESIZE,
            Some(json!({ "sessionId": term_open.session_id, "cols": 110, "rows": 36 })),
        )
        .await;
    assert_eq!((resized.cols, resized.rows), (110, 36));

    let closed: TerminalCloseResult = mobile_client
        .call_ok(
            shared::TERMINAL_CLOSE,
            Some(json!({ "sessionId": term_open.session_id })),
        )
        .await;
    assert!(closed.closed);

    // 2d. Mobile `push.register`, Desktop `devices.list` redaction, Mobile disconnect, then
    //     approval request triggers privacy-preserving `relay.push` on Mock Relay!
    let mobile_apns_token = "f0".repeat(32);
    let push_reg: PushRegisterResult = mobile_client
        .call_ok(
            shared::PUSH_REGISTER,
            Some(json!({
                "deviceToken": mobile_apns_token,
                "environment": "production",
                "bundleId": "dev.pigcode.mobile",
                "notifyApprovals": true,
                "notifyRunCompleted": true,
                "notifyRunFailed": true
            })),
        )
        .await;
    assert!(push_reg.registered);
    assert!(push_reg.apns_enabled);

    let devices_raw = desktop_client
        .call_raw(desktop_only::DEVICES_LIST, None)
        .await;
    let devices_json = serde_json::to_string(&devices_raw).expect("ser devices.list");
    assert!(
        !devices_json.contains(&mobile_apns_token) && !devices_json.contains("deviceToken"),
        "devices.list must redact raw APNs deviceToken: {devices_json}"
    );
    let devices: DevicesListResult =
        serde_json::from_value(devices_raw).expect("decode DevicesListResult");
    let mobile_summary = devices
        .devices
        .iter()
        .find(|d| d.role == DeviceRole::Mobile)
        .expect("mobile device listed");
    assert_eq!(
        mobile_summary
            .extensions
            .as_ref()
            .expect("mobile extensions")["apns"]["tokenConfigured"],
        json!(true)
    );
    let mobile_device_id = mobile_summary.device_id.clone();

    // Disconnect Mobile client and wait until Host marks it offline.
    mobile_client.close().await;
    for _ in 0..40 {
        if !transport.device_store().is_device_online(&mobile_device_id) {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(!transport.device_store().is_device_online(&mobile_device_id));

    // Over the live Desktop Noise IK link, trigger a run requiring approval on a sensitive command.
    let approval_thread: ThreadCreateResult = desktop_client
        .call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-desk-approval-apns",
                "projectId": project_id,
                "instanceId": "antigravity-work",
                "permissionMode": PermissionMode::ApprovalRequired,
                "text": "NEEDS_APPROVAL cleanup"
            })),
        )
        .await;
    let _ = approval_thread.run_id;

    let push_frame = timeout(Duration::from_secs(10), relay.pushes_rx.recv())
        .await
        .expect("timed out waiting for offline approval relay.push")
        .expect("relay push channel closed");
    let push_json = serde_json::to_string(&push_frame).expect("ser push");
    assert_eq!(push_frame["type"], json!("relay.push"));
    assert_eq!(
        push_frame["target"]["deviceToken"],
        json!(mobile_apns_token)
    );
    assert_eq!(push_frame["target"]["environment"], json!("production"));
    assert_eq!(
        push_frame["notification"]["event"],
        json!("approval_required")
    );
    assert_eq!(
        push_frame["notification"]["threadId"],
        json!(approval_thread.thread.id.0)
    );
    assert!(
        !push_json.contains("rm -rf")
            && !push_json.contains("/Users/secret")
            && !push_json.contains("creds.env"),
        "APNs push payload must NEVER leak sensitive commands or host paths: {push_json}"
    );

    // Clean teardown.
    desktop_client.close().await;
    runtime.shutdown().await;
    relay.shutdown();
}

/// Strips ANSI CSI (`ESC [ ... final`), OSC (`ESC ] ... BEL/ST`), and 2-byte ESC sequences while
/// preserving UTF-8 characters intact so terminal assertions stay resilient to Windows ConPTY VT
/// framing.
fn strip_ansi_sequences(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
