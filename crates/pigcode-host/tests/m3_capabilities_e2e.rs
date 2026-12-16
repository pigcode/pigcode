//! Cross-host Noise IK end-to-end integration tests for M3 Core Capability Plugins (RFC 05):
//! - Slice 1 (MCP): `mcp.upsert` (sealed secrets) -> `mcp.list` (redacted) -> `mcp.probe` (live
//!   local mock HTTP MCP server verifying unsealed Authorization header) -> `mcp.toggle` ->
//!   `mcp.delete`, plus `HostEvent::CapabilitiesChanged { kind: Mcp }` over Noise IK.
//! - Slice 2 (Skills): `skill.upsert` -> `skill.list` -> `skill.read` -> `thread.create` with
//!   `$skill` (`skillRefs`) verifying `<attached_skills>` prompt injection & clean `MessageUser`
//!   persistence -> `skill.toggle` (disabled skill rejected on `run.start`) -> `skill.delete`.
//! - Slice 3 (ACP Extensions & Official Registry): `agent.configure` with `secretEnv` (sealed,
//!   never plaintext in `settings.json`) -> `agent.probe` (draft + saved verifying unsealed secret
//!   env) -> `acp.registry.list` -> `acp.registry.install` (local mock HTTP Registry serving
//!   verified SHA-256 `.tar.gz` binary archive + live probe) -> `acp.registry.uninstall`
//!   (removing files) -> `agent.delete` (protecting built-in `claude`).
//! - Mobile role isolation over real Noise IK: read-only redacted `mcp.list` & `skill.list`
//!   (zero host filesystem paths leaked) and strict `FORBIDDEN` on all 15 write/read/probe/registry
//!   desktop-only M3 methods.

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use pigcode_client::{CapabilityRpcExt, ClientStore, RemotePairingUpdate, RemoteRpcSession};
use pigcode_host::admin_socket::AdminSocketClient;
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, RunEventSink,
    SendTurnRequest, TurnOutcome,
};
use pigcode_host::capabilities::{McpScanRoots, SkillScanRoots};
use pigcode_host::transport::LanServerConfig;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::domain::{
    AgentModelOption, CapabilityChangeKind, CommandId, DevicePlatform, DeviceRole, HostEvent,
    McpServerScope, McpServerSource, McpTransport, PermissionMode, ProjectId, RunId, RunStatus,
    SkillRef, SkillScope, SkillSource, ThreadEventPayload,
};
use pigcode_protocol::framing::{FrameReassembler, encode_frames, encode_json_for_role};
use pigcode_protocol::methods::{
    AcpRegistryInstallParams, AcpRegistryListParams, AcpRegistryUninstallParams,
    AgentConfigureParams, AgentConfigureResult, AgentDeleteParams, AgentListResult,
    AgentProbeParams, McpDeleteParams, McpListParams, McpListResult, McpProbeParams,
    McpToggleParams, McpUpsertParams, PairingConfirmParams, PairingStartParams, ProjectAddParams,
    ProjectAddResult, RunStartParams, SkillDeleteParams, SkillListParams, SkillListResult,
    SkillReadParams, SkillToggleParams, SkillUpsertParams, ThreadCreateParams, ThreadCreateResult,
    ThreadDraftOptionsResult, ThreadEventsParams, ThreadEventsResult, desktop_only, shared,
};
use pigcode_protocol::noise::{NoiseHandshake, StaticKeypair, StaticPublicKey};
use pigcode_protocol::pairing::{DesktopPairPayload, HandshakeControlFrame, NoiseMsg0Payload};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
use pigcode_protocol::{AcpDistributionKind, MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tar::Builder as TarBuilder;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Recording Echo Adapter (verifies exact `$skill` turn prompt injection)
// ---------------------------------------------------------------------------

struct PromptCaptureAdapter {
    captured_prompts: Arc<Mutex<Vec<String>>>,
}

impl PromptCaptureAdapter {
    fn new(captured_prompts: Arc<Mutex<Vec<String>>>) -> Self {
        Self { captured_prompts }
    }
}

impl AgentAdapter for PromptCaptureAdapter {
    fn id(&self) -> &str {
        "skill-capture"
    }

    fn display_name(&self) -> &str {
        "Skill Capture Mock"
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures::default()
    }

    fn detect<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: true,
                version: Some("1.0.0".to_owned()),
                ..AgentDetection::default()
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn create_session<'a>(
        &'a self,
        _request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async {
            Ok(AdapterSessionHandle {
                session_id: format!("cap_{}", Uuid::new_v4().simple()),
                native_session_id: Some("native-cap-1".to_owned()),
                live_only: true,
            })
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        _sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        let store = Arc::clone(&self.captured_prompts);
        Box::pin(async move {
            store
                .lock()
                .expect("lock captured_prompts")
                .push(request.prompt);
            Ok(TurnOutcome {
                native_session_id: Some("native-cap-1".to_owned()),
                final_text: Some("captured ok".to_owned()),
                stop_reason: Some("end_turn".to_owned()),
                dispose_after_turn: false,
                usage: None,
            })
        })
    }

    fn interrupt<'a>(
        &'a self,
        _session_id: &'a str,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

// ---------------------------------------------------------------------------
// Local Mock HTTP MCP Server (verifies unsealed secret Authorization header)
// ---------------------------------------------------------------------------

async fn start_mock_http_mcp_server(
    expected_auth: String,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock MCP HTTP server");
    let addr = listener.local_addr().expect("mock MCP addr");
    let expected = Arc::new(expected_auth);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let expected = Arc::clone(&expected);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req: Request<Incoming>| {
                    let expected = Arc::clone(&expected);
                    async move {
                        let auth_ok = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .is_some_and(|v| v == expected.as_str());
                        if !auth_ok {
                            return Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(StatusCode::UNAUTHORIZED)
                                    .body(Full::new(Bytes::from_static(b"unauthorized")))
                                    .expect("401 response"),
                            );
                        }
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let val: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
                        let id = val.get("id").cloned().unwrap_or(Value::Null);
                        let method = val.get("method").and_then(Value::as_str).unwrap_or("");
                        let resp_json = match method {
                            "initialize" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "serverInfo": {
                                        "name": "mock-remote-mcp",
                                        "version": "2.4.0"
                                    },
                                    "capabilities": { "tools": {} }
                                }
                            }),
                            "tools/list" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [
                                        {
                                            "name": "search_issues",
                                            "description": "Search issue tracker"
                                        }
                                    ]
                                }
                            }),
                            _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                        };
                        let bytes = serde_json::to_vec(&resp_json).unwrap_or_default();
                        Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(bytes)))
                            .expect("200 response"))
                    }
                });
                drop(
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, service)
                        .await,
                );
            });
        }
    });

    (format!("http://{addr}/mcp"), handle)
}

// ---------------------------------------------------------------------------
// Local Mock ACP Script & Official ACP Registry HTTP Server
// ---------------------------------------------------------------------------

fn python_executable() -> PathBuf {
    for candidate in ["python3", "python"] {
        if let Some(found) =
            pigcode_host::agents::acp::catalog::resolve_executable(Path::new(candidate), None)
            && std::process::Command::new(&found)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
        {
            return found;
        }
    }
    panic!("python3 or python executable is required to run ACP E2E tests");
}

const MOCK_ACP_PROBE_PY: &str = r#"#!/usr/bin/env python3
import json
import os
import sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        token = os.environ.get("CUSTOM_ACP_TOKEN", "")
        name = "mock-acp-secret-ok" if token == "acp-secret-999" else "mock-acp-registry-agent"
        resp = {
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": name, "version": "3.2.1"},
                "agentCapabilities": {
                    "loadSession": True,
                    "mcpCapabilities": {"http": True, "sse": False},
                    "promptCapabilities": {"image": True},
                    "sessionCapabilities": {"resume": {}, "fork": {}, "close": {}}
                },
                "authMethods": [{"id": "api-key", "name": "API Key"}]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
        break
"#;

fn build_mock_acp_tar_gz() -> (Vec<u8>, String) {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut tar = TarBuilder::new(&mut gz);
        if cfg!(windows) {
            let py_bytes = MOCK_ACP_PROBE_PY.as_bytes();
            let mut py_header = tar::Header::new_gnu();
            py_header.set_size(py_bytes.len() as u64);
            py_header.set_mode(0o755);
            py_header.set_cksum();
            tar.append_data(&mut py_header, "bin/mock-acp-agent.py", py_bytes)
                .expect("append python script to tar");

            let python = python_executable();
            let python_quoted = python.to_string_lossy().replace('"', "");
            let cmd_script =
                format!("@echo off\r\n\"{python_quoted}\" -u \"%~dp0mock-acp-agent.py\" %*\r\n");
            let cmd_bytes = cmd_script.as_bytes();
            let mut cmd_header = tar::Header::new_gnu();
            cmd_header.set_size(cmd_bytes.len() as u64);
            cmd_header.set_mode(0o755);
            cmd_header.set_cksum();
            tar.append_data(&mut cmd_header, "bin/mock-acp-agent.cmd", cmd_bytes)
                .expect("append cmd wrapper to tar");
        } else {
            let script_bytes = MOCK_ACP_PROBE_PY.as_bytes();
            let mut header = tar::Header::new_gnu();
            header.set_size(script_bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, "bin/mock-acp-agent", script_bytes)
                .expect("append script to tar");
        }
        tar.finish().expect("finish tar");
    }
    let archive_bytes = gz.finish().expect("finish gzip");
    let sha256 = hex::encode(Sha256::digest(&archive_bytes));
    (archive_bytes, sha256)
}

async fn start_mock_acp_registry_server(
    host_platform: String,
    archive_bytes: Vec<u8>,
    archive_sha256: String,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock ACP registry server");
    let addr = listener.local_addr().expect("registry addr");
    let archive_url = format!("http://{addr}/downloads/mock-acp-1.0.0.tar.gz");
    let mock_cmd = if cfg!(windows) {
        "./bin/mock-acp-agent.cmd"
    } else {
        "./bin/mock-acp-agent"
    };
    let registry_doc = Arc::new(
        serde_json::to_vec(&json!({
            "version": "1",
            "agents": [
                {
                    "id": "mock-registry-acp",
                    "name": "Mock Registry ACP",
                    "version": "1.0.0",
                    "description": "Verified test ACP agent from local mock registry",
                    "repository": "https://example.com/mock-registry-acp",
                    "distribution": {
                        "binary": {
                            host_platform: {
                                "archive": archive_url,
                                "cmd": mock_cmd,
                                "args": [],
                                "sha256": archive_sha256
                            }
                        }
                    }
                }
            ]
        }))
        .expect("serialize mock registry.json"),
    );
    let archive = Arc::new(archive_bytes);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let doc = Arc::clone(&registry_doc);
            let archive = Arc::clone(&archive);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req: Request<Incoming>| {
                    let doc = Arc::clone(&doc);
                    let archive = Arc::clone(&archive);
                    async move {
                        let path = req.uri().path();
                        if path == "/registry.json" {
                            Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from((*doc).clone())))
                                    .expect("registry.json response"),
                            )
                        } else if path == "/downloads/mock-acp-1.0.0.tar.gz" {
                            Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/gzip")
                                .body(Full::new(Bytes::from((*archive).clone())))
                                .expect("archive response"))
                        } else {
                            Ok(Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::new(Bytes::from_static(b"not found")))
                                .expect("404 response"))
                        }
                    }
                });
                drop(
                    hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, service)
                        .await,
                );
            });
        }
    });

    (format!("http://{addr}/registry.json"), handle)
}

// ---------------------------------------------------------------------------
// Minimal Noise IK Mobile Peer Client (over LAN WS for strict role checks)
// ---------------------------------------------------------------------------

struct MobileNoisePeer {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    transport: pigcode_protocol::noise::NoiseTransport,
    reassembler: FrameReassembler,
    next_id: u64,
}

impl MobileNoisePeer {
    async fn connect_paired_over_lan(
        ws_url: &str,
        host_pub: &StaticPublicKey,
        mobile_kp: &StaticKeypair,
    ) -> Self {
        let (mut ws, _) = connect_async(ws_url).await.expect("connect mobile LAN WS");

        let msg0_payload = NoiseMsg0Payload::DeviceConnect {
            revocation_notice: None,
        };
        let mut hs =
            NoiseHandshake::new_initiator(&mobile_kp.private, host_pub).expect("noise init");
        let msg0 = hs
            .write_message(&serde_json::to_vec(&msg0_payload).expect("encode msg0"))
            .expect("write msg0");
        ws.send(Message::Binary(msg0.into()))
            .await
            .expect("send msg0");

        let msg1 = recv_bin(&mut ws).await;
        let _ = hs.read_message(&msg1).expect("read msg1");
        let mut transport = hs.into_transport().expect("into transport");
        let mut ctrl_reassembler = FrameReassembler::new(32 * 1024);

        send_ctrl(
            &mut ws,
            &mut transport,
            &HandshakeControlFrame::SessionHello {
                min_version: MIN_PROTOCOL_VERSION,
                max_version: MAX_PROTOCOL_VERSION,
                role: DeviceRole::Mobile,
                capabilities: vec!["mcp".to_owned(), "skills".to_owned()],
            },
        )
        .await;
        let welcome = recv_ctrl(&mut ws, &mut transport, &mut ctrl_reassembler).await;
        assert!(matches!(
            welcome,
            HandshakeControlFrame::SessionWelcome { .. }
        ));

        Self {
            ws,
            transport,
            reassembler: FrameReassembler::for_role(DeviceRole::Mobile),
            next_id: 1,
        }
    }

    async fn call_raw(&mut self, method: &str, params: Option<Value>) -> RpcMessage {
        let id = format!("mob-{}", self.next_id);
        self.next_id += 1;
        let req = RpcMessage::Request(RpcRequest::new(id.clone(), method.to_owned(), params));
        let frames = encode_json_for_role(&req, DeviceRole::Mobile).expect("encode mobile req");
        for frame in frames {
            let ct = self.transport.encrypt(&frame).expect("encrypt");
            self.ws
                .send(Message::Binary(ct.into()))
                .await
                .expect("send mobile frame");
        }
        let started = Instant::now();
        let deadline = started + Duration::from_secs(15);
        let mut frames_seen = 0usize;
        let mut skipped_messages: Vec<String> = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let ct = timeout(remaining, recv_bin(&mut self.ws))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "wait mobile rpc response timed out after {}ms for method `{method}` (id={id}, frames_seen={frames_seen}, recent_other_msgs={skipped_messages:?})",
                        started.elapsed().as_millis()
                    )
                });
            frames_seen += 1;
            let plain = self.transport.decrypt(&ct).expect("decrypt");
            let Some(logical) = self.reassembler.push_frame(&plain).expect("reassemble") else {
                continue;
            };
            let msg: RpcMessage = serde_json::from_slice(&logical).expect("decode rpc msg");
            match &msg {
                RpcMessage::Success(ok) if ok.id == id => return msg,
                RpcMessage::Failure(fail) if fail.id == id => return msg,
                RpcMessage::Notification(notif) => {
                    if skipped_messages.len() < 8 {
                        skipped_messages.push(format!("notif:{}", notif.method));
                    }
                    continue;
                }
                RpcMessage::Success(ok) => {
                    if skipped_messages.len() < 8 {
                        skipped_messages.push(format!("ok:{}", ok.id));
                    }
                    continue;
                }
                RpcMessage::Failure(fail) => {
                    if skipped_messages.len() < 8 {
                        skipped_messages.push(format!("err:{}", fail.id));
                    }
                    continue;
                }
                RpcMessage::Request(other_req) => {
                    if skipped_messages.len() < 8 {
                        skipped_messages.push(format!("req:{}", other_req.method));
                    }
                    continue;
                }
            }
        }
    }
}

async fn recv_bin(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Vec<u8> {
    while let Some(item) = ws.next().await {
        match item.expect("ws msg") {
            Message::Binary(b) => return b.to_vec(),
            Message::Ping(p) => {
                drop(ws.send(Message::Pong(p)).await);
            }
            _ => {}
        }
    }
    panic!("websocket closed unexpectedly");
}

async fn send_ctrl(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    transport: &mut pigcode_protocol::noise::NoiseTransport,
    frame: &HandshakeControlFrame,
) {
    let bytes = serde_json::to_vec(frame).expect("encode ctrl");
    for chunk in encode_frames(&bytes, 32 * 1024).expect("chunk ctrl") {
        let ct = transport.encrypt(&chunk).expect("encrypt ctrl");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send ctrl");
    }
}

async fn recv_ctrl(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    transport: &mut pigcode_protocol::noise::NoiseTransport,
    reassembler: &mut FrameReassembler,
) -> HandshakeControlFrame {
    loop {
        let ct = recv_bin(ws).await;
        let plain = transport.decrypt(&ct).expect("decrypt ctrl");
        if let Some(logical) = reassembler.push_frame(&plain).expect("reassemble ctrl") {
            return serde_json::from_slice(&logical).expect("decode ctrl frame");
        }
    }
}

async fn wait_for_capability_change(
    rx: &mut broadcast::Receiver<HostEvent>,
    expected: CapabilityChangeKind,
) -> HostEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let evt = timeout(remaining, rx.recv())
            .await
            .expect("timed out waiting for HostEvent::CapabilitiesChanged")
            .expect("event channel closed");
        if matches!(&evt, HostEvent::CapabilitiesChanged { kind, .. } if *kind == expected) {
            return evt;
        }
    }
}

// ---------------------------------------------------------------------------
// Full Cross-Host Noise IK M3 Capabilities E2E Test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cross_host_noise_ik_m3_mcp_skills_acp_registry_and_mobile_isolation_e2e() {
    let tmp_profile = TempDir::new().expect("profile tempdir");
    let profile_dir = tmp_profile.path().to_path_buf();
    let tmp_project = TempDir::new().expect("project tempdir");
    let project_root = tmp_project.path().to_path_buf();

    // Seed a project-local `.claude/skills/repo-lint/SKILL.md` and `.mcp.json` to test discovery
    // & Mobile path redaction cleanly.
    let claude_skill_dir = project_root
        .join(".claude")
        .join("skills")
        .join("repo-lint");
    fs::create_dir_all(&claude_skill_dir).expect("create project .claude skill dir");
    fs::write(
        claude_skill_dir.join("SKILL.md"),
        "---\nname: repo-lint\ndescription: Project lint checklist\n---\nRun clippy cleanly.\n",
    )
    .expect("write project claude skill");
    fs::write(
        project_root.join(".mcp.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "proj-stdio": {
                    "command": "echo",
                    "args": ["hello"]
                }
            }
        }))
        .expect("serialize .mcp.json"),
    )
    .expect("write .mcp.json");

    // Start local mock HTTP MCP server and local mock Official ACP Registry server.
    let (mock_mcp_url, mock_mcp_task) =
        start_mock_http_mcp_server("Bearer super-secret-mcp-token".to_owned()).await;
    let host_platform = pigcode_host::capabilities::acp_registry::current_host_platform();
    let (archive_bytes, archive_sha256) = build_mock_acp_tar_gz();
    let (mock_registry_url, mock_registry_task) =
        start_mock_acp_registry_server(host_platform, archive_bytes, archive_sha256).await;

    // Also drop a stale `.tmp-stale-dir` under `<profileDir>/acp-registry/` to prove startup sweep!
    let stale_staging = profile_dir
        .join("acp-registry")
        .join(".tmp-stale-interrupted");
    fs::create_dir_all(&stale_staging).expect("create stale staging dir");

    let captured_prompts = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = profile_dir.clone();
    cfg.db_path = None;
    cfg.display_name = "M3 Remote Host".to_owned();

    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
    opts.orphan_sweep_grace = Duration::from_millis(300);
    opts.shutdown_grace = Duration::from_millis(300);
    opts.mcp_scan_roots_override = Some(McpScanRoots::default());
    opts.skill_scan_roots_override = Some(SkillScanRoots::default());
    opts.acp_registry_url_override = Some(mock_registry_url);
    opts.disable_ambient_cli_discovery = true;
    opts.extra_adapters
        .push(Arc::new(PromptCaptureAdapter::new(Arc::clone(
            &captured_prompts,
        ))));

    let mut host = HostRuntime::start_with_options(opts)
        .await
        .expect("start HostRuntime");
    assert!(
        !stale_staging.exists(),
        "HostRuntime startup must sweep stale .tmp-* ACP registry staging directories"
    );

    let admin = AdminSocketClient::for_profile_dir(&profile_dir).expect("admin client");
    let lan_addr = host
        .transport()
        .expect("transport")
        .lan_local_addr()
        .expect("LAN addr");
    let connect_addr = if lan_addr.ip().is_unspecified() {
        SocketAddr::from(([127, 0, 0, 1], lan_addr.port()))
    } else {
        lan_addr
    };
    let lan_ws_url = format!("ws://{connect_addr}/ws");

    // 1. Pair REAL `pigcode_client::RemoteRpcSession` (Desktop role) over Noise IK!
    let desktop_pair = admin
        .pairing_start(&PairingStartParams {
            role: DeviceRole::Desktop,
            ttl_seconds: Some(120),
        })
        .await
        .expect("start desktop pairing");
    let mut desktop_payload =
        DesktopPairPayload::from_uri_or_json(desktop_pair.pairing_uri.as_deref().expect("uri"))
            .expect("decode desktop pair payload");
    desktop_payload.lan_addresses = vec![lan_ws_url.clone()];

    let desktop_kp = StaticKeypair::generate().expect("desktop keypair");
    let admin_confirm = admin.clone();
    let pair_sid = desktop_pair.session_id.clone();
    let (_creds, remote) = RemoteRpcSession::pair_desktop(
        &desktop_kp.private,
        "M3 Remote Desktop",
        &desktop_payload,
        true,
        move |update| {
            let RemotePairingUpdate::AwaitingApproval {
                verification_code, ..
            } = update;
            let admin_c = admin_confirm.clone();
            let sid_c = pair_sid.clone();
            tokio::spawn(async move {
                admin_c
                    .pairing_confirm(&PairingConfirmParams {
                        session_id: Some(sid_c),
                        verification_code,
                    })
                    .await
                    .expect("confirm desktop pairing");
            });
        },
    )
    .await
    .expect("pair RemoteRpcSession over Noise IK");

    // Verify `session.welcome.capabilities` advertises all M3 namespaces!
    let caps = &remote.welcome().capabilities;
    assert!(caps.iter().any(|c| c == "mcp"), "caps={caps:?}");
    assert!(caps.iter().any(|c| c == "skills"), "caps={caps:?}");
    assert!(caps.iter().any(|c| c == "acp.registry"), "caps={caps:?}");

    let mut remote_events = remote.subscribe_events();
    let mut store = ClientStore::new();
    let remote_host_id = remote.welcome().host_id.clone();

    // Register a project on the remote Host.
    let added_project: ProjectAddResult = remote
        .call_typed(
            desktop_only::PROJECT_ADD,
            Some(&ProjectAddParams {
                root_path: project_root.to_string_lossy().into_owned(),
                name: Some("m3-demo".to_owned()),
            }),
        )
        .await
        .expect("remote project.add");
    let project_id: ProjectId = added_project.project.id.clone();

    // -----------------------------------------------------------------------
    // 2. Slice 1 (MCP) over Noise IK via `CapabilityRpcExt`
    // -----------------------------------------------------------------------
    let upserted_mcp = CapabilityRpcExt::mcp_upsert(
        &remote,
        &McpUpsertParams {
            id: None,
            name: "remote-tracker".to_owned(),
            scope: McpServerScope::Global {},
            transport: McpTransport::Http {
                url: mock_mcp_url.clone(),
                headers: BTreeMap::from([("X-Env".to_owned(), "e2e".to_owned())]),
                secret_header_keys: Vec::new(),
            },
            secret_env: BTreeMap::new(),
            secret_headers: BTreeMap::from([(
                "Authorization".to_owned(),
                "Bearer super-secret-mcp-token".to_owned(),
            )]),
            enabled: Some(true),
            agent_allowlist: None,
        },
    )
    .await
    .expect("remote mcp.upsert");
    let mcp_id = upserted_mcp.server.id.clone();
    let mcp_evt = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Mcp).await;
    store.apply_event_for_host(&remote_host_id, mcp_evt);
    assert_eq!(store.host_capabilities_revision(&remote_host_id), 1);

    // Confirm zero plaintext secret in settings.json!
    let settings_raw =
        fs::read_to_string(profile_dir.join("settings.json")).expect("read settings.json");
    assert!(
        !settings_raw.contains("super-secret-mcp-token"),
        "MCP secret header must never appear in plaintext inside settings.json"
    );

    // `mcp.list` returns redacted secret key names only + project `.mcp.json` discovered file.
    let mcp_list = CapabilityRpcExt::mcp_list(
        &remote,
        &McpListParams {
            project_id: Some(project_id.clone()),
        },
    )
    .await
    .expect("remote mcp.list");
    let tracker = mcp_list
        .servers
        .iter()
        .find(|s| s.id == mcp_id)
        .expect("remote-tracker in mcp.list");
    match &tracker.transport {
        McpTransport::Http {
            headers,
            secret_header_keys,
            ..
        } => {
            assert_eq!(headers.get("X-Env").map(String::as_str), Some("e2e"));
            assert!(!headers.contains_key("Authorization"));
            assert_eq!(secret_header_keys, &vec!["Authorization".to_owned()]);
        }
        other => panic!("expected HTTP transport, got {other:?}"),
    }
    assert!(
        mcp_list
            .discovered_files
            .iter()
            .any(|f| f.path.as_deref().is_some_and(|p| p.ends_with(".mcp.json"))),
        "Desktop mcp.list must include discovered .mcp.json path"
    );

    // Live `mcp.probe` against local mock HTTP MCP server (verifies unsealed Bearer token!).
    let mcp_probe = CapabilityRpcExt::mcp_probe(
        &remote,
        &McpProbeParams {
            id: mcp_id.clone(),
            project_id: Some(project_id.clone()),
        },
    )
    .await
    .expect("remote mcp.probe");
    assert!(
        mcp_probe.probe.ok,
        "probe error: {:?}",
        mcp_probe.probe.error
    );
    assert_eq!(
        mcp_probe.probe.server_name.as_deref(),
        Some("mock-remote-mcp")
    );
    assert_eq!(mcp_probe.probe.tools.len(), 1);
    assert_eq!(mcp_probe.probe.tools[0].name, "search_issues");

    // `mcp.toggle` -> disable and re-enable.
    let toggled_mcp = CapabilityRpcExt::mcp_toggle(
        &remote,
        &McpToggleParams {
            id: mcp_id.clone(),
            enabled: false,
            project_id: None,
        },
    )
    .await
    .expect("remote mcp.toggle");
    assert!(!toggled_mcp.server.enabled);
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Mcp).await;

    let deleted_mcp = CapabilityRpcExt::mcp_delete(&remote, &McpDeleteParams { id: mcp_id })
        .await
        .expect("remote mcp.delete");
    assert!(deleted_mcp.deleted);
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Mcp).await;

    // -----------------------------------------------------------------------
    // 3. Slice 2 (Skills) over Noise IK + `$skill` Turn Injection
    // -----------------------------------------------------------------------
    let upserted_skill = CapabilityRpcExt::skill_upsert(
        &remote,
        &SkillUpsertParams {
            id: None,
            slug: "code-review".to_owned(),
            scope: SkillScope::Global {},
            name: "code-review".to_owned(),
            description: "Thorough Rust code review".to_owned(),
            body: "Always inspect error handling and concurrency invariants.".to_owned(),
            compatibility: None,
            license: Some("MIT".to_owned()),
            metadata: BTreeMap::new(),
        },
    )
    .await
    .expect("remote skill.upsert");
    let skill_id = upserted_skill.skill.id.clone();
    assert_eq!(skill_id, "managed-global:code-review");
    let skill_evt =
        wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Skills).await;
    store.apply_event_for_host(&remote_host_id, skill_evt);
    assert_eq!(store.host_capabilities_revision(&remote_host_id), 2);

    let skill_list = CapabilityRpcExt::skill_list(
        &remote,
        &SkillListParams {
            project_id: Some(project_id.clone()),
        },
    )
    .await
    .expect("remote skill.list");
    assert!(skill_list.skills.iter().any(|s| s.id == skill_id));
    assert!(
        skill_list.skills.iter().any(|s| {
            s.name == "repo-lint"
                && matches!(&s.source, SkillSource::ProjectClaude { path: Some(_) })
        }),
        "Desktop skill.list must include project .claude/skills with unredacted path"
    );

    let skill_detail = CapabilityRpcExt::skill_read(
        &remote,
        &SkillReadParams {
            id: skill_id.clone(),
            project_id: None,
        },
    )
    .await
    .expect("remote skill.read");
    assert!(
        skill_detail
            .skill
            .body
            .contains("Always inspect error handling")
    );
    assert!(skill_detail.skill.path.is_some());

    // Submit a thread turn with `$skill` ref -> verify prompt injection & clean persisted MessageUser!
    let created_thread: ThreadCreateResult = remote
        .call_typed(
            shared::THREAD_CREATE,
            Some(&ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: project_id.clone(),
                worktree_id: None,
                instance_id: "skill-capture".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Review main.rs".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: vec![SkillRef {
                    id: skill_id.clone(),
                    name: "code-review".to_owned(),
                }],
            }),
        )
        .await
        .expect("thread.create with skill_refs");

    let run_report = timeout(
        Duration::from_secs(5),
        host.scheduler()
            .expect("scheduler")
            .wait_for_run(&created_thread.run_id),
    )
    .await
    .expect("wait skill run")
    .expect("skill run report");
    assert_eq!(run_report.status, RunStatus::Completed);

    {
        let prompts = captured_prompts.lock().expect("lock prompts");
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("<attached_skills>"));
        assert!(prompts[0].contains("name=\"code-review\""));
        assert!(prompts[0].contains("Always inspect error handling and concurrency invariants."));
        assert!(prompts[0].ends_with("Review main.rs"));
    }

    let events: ThreadEventsResult = remote
        .call_typed(
            shared::THREAD_EVENTS,
            Some(&ThreadEventsParams {
                thread_id: created_thread.thread.id.clone(),
                before_seq: None,
                after_seq: None,
                limit: Some(50),
            }),
        )
        .await
        .expect("thread.events");
    let user_msg = events
        .events
        .iter()
        .find_map(|ev| match &ev.payload {
            ThreadEventPayload::MessageUser {
                text, skill_refs, ..
            } => Some((text, skill_refs)),
            _ => None,
        })
        .expect("MessageUser event");
    assert_eq!(user_msg.0, "Review main.rs");
    assert_eq!(user_msg.1.len(), 1);
    assert_eq!(user_msg.1[0].id, skill_id);

    // Disable the skill -> subsequent `run.start` referencing it MUST fail cleanly with InvalidParams!
    let toggled_skill = CapabilityRpcExt::skill_toggle(
        &remote,
        &SkillToggleParams {
            id: skill_id.clone(),
            enabled: false,
            project_id: None,
        },
    )
    .await
    .expect("remote skill.toggle disable");
    assert!(!toggled_skill.skill.enabled);
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Skills).await;

    let disabled_run_err = remote
        .call_raw(
            shared::RUN_START,
            Some(
                serde_json::to_value(RunStartParams {
                    kb_refs: Vec::new(),
                    command_id: CommandId(Uuid::new_v4().to_string()),
                    thread_id: created_thread.thread.id.clone(),
                    text: "Try disabled skill".to_owned(),
                    instance_id: Some("skill-capture".to_owned()),
                    model_id: None,
                    effort: None,
                    permission_mode: None,
                    plan_mode: None,
                    attachment_ids: Vec::new(),
                    skill_refs: vec![SkillRef {
                        id: skill_id.clone(),
                        name: "code-review".to_owned(),
                    }],
                })
                .expect("encode run.start"),
            ),
        )
        .await
        .expect_err("disabled skill_ref must reject run.start");
    assert!(
        matches!(
            disabled_run_err,
            pigcode_client::RemoteClientError::Rpc {
                code: ErrorCode::InvalidParams,
                ..
            }
        ),
        "expected InvalidParams for disabled skill, got {disabled_run_err:?}"
    );

    let deleted_skill = CapabilityRpcExt::skill_delete(
        &remote,
        &SkillDeleteParams {
            id: skill_id,
            project_id: None,
        },
    )
    .await
    .expect("remote skill.delete");
    assert!(deleted_skill.deleted);
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Skills).await;

    // -----------------------------------------------------------------------
    // 4. Slice 3 (Custom ACP `secretEnv` + `agent.probe` + Official ACP Registry)
    // -----------------------------------------------------------------------
    let python = python_executable();
    let custom_acp_script = tmp_project.path().join("custom_acp_probe.py");
    fs::write(&custom_acp_script, MOCK_ACP_PROBE_PY).expect("write custom ACP script");

    // Probe an unsaved draft config first.
    let draft_probe = CapabilityRpcExt::agent_probe(
        &remote,
        &AgentProbeParams {
            instance_id: None,
            agent_id: Some("acp".to_owned()),
            draft_config: Some(json!({
                "binaryPath": python.to_string_lossy(),
                "launchArgs": ["-u", custom_acp_script.to_string_lossy()],
                "secretEnv": {
                    "CUSTOM_ACP_TOKEN": "acp-secret-999"
                }
            })),
        },
    )
    .await
    .expect("remote agent.probe draft");
    assert!(
        draft_probe.probe.ok,
        "draft probe failed: {:?}",
        draft_probe.probe.error
    );
    assert_eq!(
        draft_probe.probe.agent_name.as_deref(),
        Some("mock-acp-secret-ok")
    );
    assert!(draft_probe.probe.capabilities.mcp_http);
    assert!(draft_probe.probe.capabilities.image_prompt);

    // Persist the custom ACP instance with plain `env`, sealed `secretEnv`, `authMethodId`, and
    // `liveOnly`; verify sanitized `configSummary` is returned to Desktop with zero plaintext
    // secrets in `settings.json` or RPC responses, and probe by saved `instanceId`!
    let configured_acp: AgentConfigureResult = remote
        .call_typed(
            desktop_only::AGENT_CONFIGURE,
            Some(&AgentConfigureParams {
                instance_id: Some("custom-acp-e2e".to_owned()),
                agent_id: "acp".to_owned(),
                display_name: Some("Custom ACP E2E".to_owned()),
                config: json!({
                    "binaryPath": python.to_string_lossy(),
                    "launchArgs": ["-u", custom_acp_script.to_string_lossy()],
                    "env": {
                        "PLAIN_ACP_FLAG": "enabled"
                    },
                    "secretEnv": {
                        "CUSTOM_ACP_TOKEN": "acp-secret-999"
                    },
                    "authMethodId": "api-key",
                    "liveOnly": true
                }),
            }),
        )
        .await
        .expect("remote agent.configure custom ACP");
    assert_eq!(configured_acp.instance.id, "custom-acp-e2e");
    let cfg_summary = configured_acp
        .instance
        .config_summary
        .as_ref()
        .expect("Desktop agent.configure must populate config_summary");
    assert_eq!(
        cfg_summary.command.as_deref(),
        Some(python.to_string_lossy().as_ref())
    );
    assert_eq!(
        cfg_summary.args,
        vec![
            "-u".to_owned(),
            custom_acp_script.to_string_lossy().into_owned()
        ]
    );
    assert_eq!(
        cfg_summary.env.get("PLAIN_ACP_FLAG").map(String::as_str),
        Some("enabled")
    );
    assert!(!cfg_summary.env.contains_key("CUSTOM_ACP_TOKEN"));
    assert_eq!(
        cfg_summary.secret_env_keys,
        vec!["CUSTOM_ACP_TOKEN".to_owned()]
    );
    assert_eq!(cfg_summary.auth_method_id.as_deref(), Some("api-key"));
    assert!(cfg_summary.live_only);
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Agents).await;

    // Desktop `agent.list` must also return populated sanitized `config_summary` without plaintext secrets.
    let agent_list: AgentListResult = remote
        .call_typed::<Value, _>(desktop_only::AGENT_LIST, None)
        .await
        .expect("remote agent.list");
    let listed_custom = agent_list
        .instances
        .iter()
        .find(|inst| inst.id == "custom-acp-e2e")
        .expect("custom-acp-e2e in agent.list");
    assert_eq!(listed_custom.config_summary.as_ref(), Some(cfg_summary));
    let agent_list_json = serde_json::to_string(&agent_list).expect("serialize agent.list");
    assert!(
        !agent_list_json.contains("acp-secret-999"),
        "agent.list must NEVER leak plaintext secretEnv values"
    );

    let settings_after_acp =
        fs::read_to_string(profile_dir.join("settings.json")).expect("read settings.json");
    assert!(
        !settings_after_acp.contains("acp-secret-999"),
        "ACP secretEnv must NEVER be stored in plaintext inside settings.json"
    );

    let saved_probe = CapabilityRpcExt::agent_probe(
        &remote,
        &AgentProbeParams {
            instance_id: Some("custom-acp-e2e".to_owned()),
            agent_id: None,
            draft_config: None,
        },
    )
    .await
    .expect("remote agent.probe saved instance");
    assert!(saved_probe.probe.ok);
    assert_eq!(
        saved_probe.probe.agent_name.as_deref(),
        Some("mock-acp-secret-ok"),
        "saved agent.probe must unseal and inject secretEnv into the probe child process"
    );

    // Official ACP Registry: `list` -> `install` (verified SHA-256 tar.gz + probe) -> `list` -> `uninstall`!
    let reg_list_before = CapabilityRpcExt::acp_registry_list(
        &remote,
        &AcpRegistryListParams {
            force_refresh: true,
        },
    )
    .await
    .expect("remote acp.registry.list before install");
    assert_eq!(reg_list_before.entries.len(), 1);
    assert_eq!(reg_list_before.entries[0].id, "mock-registry-acp");
    assert_eq!(
        reg_list_before.entries[0].distribution_kind,
        AcpDistributionKind::Binary
    );
    assert!(reg_list_before.entries[0].installed_instance_id.is_none());

    let listed = serde_json::to_value(&reg_list_before.entries[0]).unwrap();
    let revision = listed["entryRevision"].as_str().expect("reviewed manifest");
    assert_eq!(revision.len(), 64);
    let changed = json!({"registryId":"mock-registry-acp","expectedRevision":"stale"});
    assert!(
        remote
            .call_typed::<_, Value>("acp.registry.prepare", Some(&changed))
            .await
            .is_err()
    );
    // The new flow must not silently install an instance before confirmation.
    let prepared: Value = remote
        .call_typed(
            "acp.registry.prepare",
            Some(&json!({
                "registryId":"mock-registry-acp","expectedRevision":revision
            })),
        )
        .await
        .expect("prepare without creating");
    let prepared_id = prepared["preparedId"].as_str().unwrap();
    // A staged copy from another revision cannot satisfy a new request.
    assert!(
        remote
            .call_typed::<_, Value>("acp.registry.prepare", Some(&changed))
            .await
            .is_err()
    );
    assert_eq!(prepared["registryId"], "mock-registry-acp");
    let runtime = profile_dir.join("acp-registry/mock-registry-acp/1.0.0");
    assert!(
        !runtime.exists(),
        "preparing a binary must not replace an existing runtime"
    );
    let failed = remote
        .call_typed::<_, Value>(
            "agent.create",
            Some(&json!({
                "commandId":"conflicting-install","instanceId":"codex","driverKind":"acpRegistry",
                "source":{"kind":"registry","preparedId":prepared_id}
            })),
        )
        .await;
    assert!(failed.is_err());
    assert!(
        !runtime.exists(),
        "a failed save must roll back its directory"
    );
    let pending: Value = remote
        .call_typed::<Value, _>("agent.list", None)
        .await
        .unwrap();
    assert!(
        pending["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["registryId"] != "mock-registry-acp")
    );
    let create = json!({
        "commandId":"cmd-registry-test", "instanceId":"acpRegistry_demo", "driverKind":"acpRegistry",
        "displayName":"公司 ACP", "source":{"kind":"registry","preparedId":prepared_id}
    });
    let created: Value = remote
        .call_typed("agent.create", Some(&create))
        .await
        .expect("commit prepared runtime");
    assert!(runtime.is_dir(), "confirmation must publish the runtime");
    let replay: Value = remote
        .call_typed("agent.create", Some(&create))
        .await
        .expect("replay after consumption");
    assert_eq!(created, replay);
    let saved: Value = remote
        .call_typed::<Value, _>("agent.list", None)
        .await
        .unwrap();
    let item = saved["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "acpRegistry_demo")
        .unwrap();
    assert_eq!(item["displayName"], "公司 ACP");
    assert_eq!(item["registryId"], "mock-registry-acp");
    assert_eq!(item["origin"], "registry");
    let duplicate = remote
        .call_typed::<_, Value>(
            "acp.registry.prepare",
            Some(&json!({"registryId":"mock-registry-acp"})),
        )
        .await;
    assert!(duplicate.is_err());
    let _: Value = remote
        .call_typed(
            "agent.delete",
            Some(&json!({"instanceId":"acpRegistry_demo","removeRegistryFiles":false})),
        )
        .await
        .unwrap();
    let mut stale = create;
    stale["commandId"] = json!("new-creation");
    assert!(
        remote
            .call_typed::<_, Value>("agent.create", Some(&stale))
            .await
            .is_err()
    );

    // The legacy single-step install also needs rollback. A conflict must
    // preserve the complete existing tree, including files created at run time.
    let marker = runtime.join("keep-existing");
    fs::write(&marker, "prior runtime").unwrap();
    let conflict = CapabilityRpcExt::acp_registry_install(
        &remote,
        &AcpRegistryInstallParams {
            registry_id: "mock-registry-acp".to_owned(),
            display_name: None,
            instance_id: Some("custom-acp-e2e".into()),
        },
    )
    .await;
    assert!(conflict.is_err());
    assert_eq!(fs::read_to_string(&marker).unwrap(), "prior runtime");

    let installed_reg = CapabilityRpcExt::acp_registry_install(
        &remote,
        &AcpRegistryInstallParams {
            registry_id: "mock-registry-acp".to_owned(),
            display_name: None,
            instance_id: None,
        },
    )
    .await
    .expect("remote acp.registry.install");
    assert_eq!(installed_reg.instance.id, "acp-mock-registry-acp");
    assert!(
        installed_reg
            .instance
            .config_summary
            .as_ref()
            .and_then(|s| s.command.as_deref())
            .is_some_and(|cmd| cmd.contains("mock-acp-agent")),
        "Desktop acp.registry.install must populate config_summary.command"
    );
    assert!(
        installed_reg.probe.ok,
        "installed registry binary probe failed: {:?}",
        installed_reg.probe.error
    );
    assert_eq!(
        installed_reg.probe.agent_name.as_deref(),
        Some("mock-acp-registry-agent")
    );
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Agents).await;

    let reg_install_dir = profile_dir
        .join("acp-registry")
        .join("mock-registry-acp")
        .join("1.0.0");
    assert!(
        reg_install_dir.is_dir(),
        "binary registry install dir must exist"
    );

    let reg_list_after = CapabilityRpcExt::acp_registry_list(
        &remote,
        &AcpRegistryListParams {
            force_refresh: false,
        },
    )
    .await
    .expect("remote acp.registry.list after install");
    assert_eq!(
        reg_list_after.entries[0].installed_instance_id.as_deref(),
        Some("acp-mock-registry-acp")
    );
    assert_eq!(
        reg_list_after.entries[0].installed_version.as_deref(),
        Some("1.0.0")
    );

    // A user may have configured a local instance with a program in
    // the managed tree. That does not give the local instance a registry ID.
    let managed_program = installed_reg
        .instance
        .config_summary
        .as_ref()
        .unwrap()
        .command
        .as_ref()
        .unwrap();
    let _:Value=remote.call_typed("agent.create",Some(&json!({
        "commandId":"local-runtime", "instanceId":"uses_runtime", "driverKind":"acpRegistry",
        "source":{"kind":"local"}, "config":{"binaryPath":managed_program}
    }))).await.unwrap();
    let uninstall = AcpRegistryUninstallParams {
        instance_id: "acp-mock-registry-acp".into(),
        remove_files: true,
    };
    assert!(
        CapabilityRpcExt::acp_registry_uninstall(&remote, &uninstall)
            .await
            .is_err()
    );
    assert!(std::path::Path::new(managed_program).is_file());
    #[cfg(unix)]
    {
        let link = tmp_project.path().join("alternate-link");
        std::os::unix::fs::symlink(managed_program, &link).unwrap();
        let _:Value=remote.call_typed("agent.configure",Some(&json!({
            "agentId":"acp","instanceId":"uses_runtime","config":{"binaryPath":link,"enabled":false}
        }))).await.unwrap();
        assert!(
            CapabilityRpcExt::acp_registry_uninstall(&remote, &uninstall)
                .await
                .is_err()
        );
        assert!(link.is_file());
    }
    let _: Value = remote
        .call_typed("agent.delete", Some(&json!({"instanceId":"uses_runtime"})))
        .await
        .unwrap();

    let uninstalled_reg = CapabilityRpcExt::acp_registry_uninstall(
        &remote,
        &AcpRegistryUninstallParams {
            instance_id: "acp-mock-registry-acp".to_owned(),
            remove_files: true,
        },
    )
    .await
    .expect("remote acp.registry.uninstall");
    assert!(uninstalled_reg.uninstalled);
    assert!(uninstalled_reg.removed_files);
    assert!(
        !profile_dir
            .join("acp-registry")
            .join("mock-registry-acp")
            .exists(),
        "remove_files=true must remove <profileDir>/acp-registry/<id>/"
    );
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Agents).await;

    // -----------------------------------------------------------------------
    // 5. Mobile Role Isolation over real Noise IK (read-only redacted + FORBIDDEN)
    // -----------------------------------------------------------------------
    let mobile_kp = StaticKeypair::generate().expect("generate mobile keypair");
    host.transport()
        .expect("transport")
        .device_store()
        .upsert_paired_device(
            mobile_kp.public,
            "M3 Test iPhone".to_owned(),
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            None,
        )
        .expect("register mobile device");
    let host_pub = StaticPublicKey::from_base64url(&desktop_payload.host_key).expect("host pubkey");

    let mut mobile =
        MobileNoisePeer::connect_paired_over_lan(&lan_ws_url, &host_pub, &mobile_kp).await;

    // Mobile `thread.draftOptions` MUST omit `config_summary` and NEVER leak host paths or env!
    match mobile.call_raw(shared::THREAD_DRAFT_OPTIONS, None).await {
        RpcMessage::Success(ok) => {
            let raw_json = serde_json::to_string(&ok.result).expect("serialize draftOptions");
            assert!(
                !raw_json.contains("configSummary"),
                "Mobile thread.draftOptions must omit configSummary: {raw_json}"
            );
            assert!(
                !raw_json.contains("PLAIN_ACP_FLAG") && !raw_json.contains("acp-secret-999"),
                "Mobile thread.draftOptions must NEVER leak agent env or secrets: {raw_json}"
            );
            assert!(
                !raw_json.contains(&custom_acp_script.to_string_lossy().to_string()),
                "Mobile thread.draftOptions must NEVER leak host binary/script paths: {raw_json}"
            );
            let draft: ThreadDraftOptionsResult =
                serde_json::from_value(ok.result).expect("decode ThreadDraftOptionsResult");
            assert!(
                draft.instances.iter().any(|i| i.id == "custom-acp-e2e"),
                "custom-acp-e2e must be synced into Mobile draftOptions"
            );
            assert!(
                draft
                    .instances
                    .iter()
                    .all(|inst| inst.config_summary.is_none()),
                "every Mobile AgentInstanceOption must have config_summary == None"
            );
        }
        other => panic!("expected Success for mobile thread.draftOptions, got {other:?}"),
    }

    // Now delete `custom-acp-e2e` and verify built-in `claude` protection!
    let del_custom = CapabilityRpcExt::agent_delete(
        &remote,
        &AgentDeleteParams {
            instance_id: "custom-acp-e2e".to_owned(),
            remove_registry_files: false,
        },
    )
    .await
    .expect("remote agent.delete custom ACP");
    assert!(del_custom.deleted);
    let _ = wait_for_capability_change(&mut remote_events, CapabilityChangeKind::Agents).await;

    let del_builtin_err = CapabilityRpcExt::agent_delete(
        &remote,
        &AgentDeleteParams {
            instance_id: "claude".to_owned(),
            remove_registry_files: false,
        },
    )
    .await
    .expect_err("deleting built-in claude instance must be rejected");
    assert!(matches!(
        del_builtin_err,
        pigcode_client::RemoteClientError::Rpc {
            code: ErrorCode::InvalidParams,
            ..
        }
    ));

    // Mobile `mcp.list` succeeds AND strips all host filesystem paths!
    match mobile
        .call_raw(
            shared::MCP_LIST,
            Some(
                serde_json::to_value(McpListParams {
                    project_id: Some(project_id.clone()),
                })
                .expect("mcp.list params"),
            ),
        )
        .await
    {
        RpcMessage::Success(ok) => {
            let list: McpListResult =
                serde_json::from_value(ok.result).expect("decode McpListResult");
            assert!(
                list.discovered_files.iter().all(|f| f.path.is_none()),
                "Mobile mcp.list must redact all discovered_files paths: {:?}",
                list.discovered_files
            );
            for srv in &list.servers {
                match &srv.source {
                    McpServerSource::ProjectFile { path }
                    | McpServerSource::ExternalCli { path, .. } => {
                        assert!(
                            path.is_none(),
                            "Mobile mcp.list must redact host path: {srv:?}"
                        );
                    }
                    McpServerSource::Builtin {} | McpServerSource::Managed {} => {}
                }
            }
        }
        other => panic!("expected Success for mobile mcp.list, got {other:?}"),
    }

    // Mobile `skill.list` succeeds AND strips all host filesystem paths!
    match mobile
        .call_raw(
            shared::SKILL_LIST,
            Some(
                serde_json::to_value(SkillListParams {
                    project_id: Some(project_id.clone()),
                })
                .expect("skill.list params"),
            ),
        )
        .await
    {
        RpcMessage::Success(ok) => {
            let list: SkillListResult =
                serde_json::from_value(ok.result).expect("decode SkillListResult");
            assert!(list.skills.iter().any(|s| s.name == "repo-lint"));
            for skill in &list.skills {
                let leaked_path = match &skill.source {
                    SkillSource::ManagedGlobal {} => None,
                    SkillSource::ProjectAgents { path }
                    | SkillSource::ProjectClaude { path }
                    | SkillSource::ExternalUser { path, .. }
                    | SkillSource::UniversalUser { path } => path.as_deref(),
                };
                assert!(
                    leaked_path.is_none(),
                    "Mobile skill.list must redact all host paths: {skill:?}"
                );
            }
        }
        other => panic!("expected Success for mobile skill.list, got {other:?}"),
    }

    // All 23 Desktop-only capability & account RPCs MUST be rejected with FORBIDDEN on Mobile role!
    let forbidden_methods = [
        desktop_only::MCP_UPSERT,
        desktop_only::MCP_TOGGLE,
        desktop_only::MCP_DELETE,
        desktop_only::MCP_PROBE,
        desktop_only::MCP_IMPORT,
        desktop_only::SKILL_READ,
        desktop_only::SKILL_UPSERT,
        desktop_only::SKILL_TOGGLE,
        desktop_only::SKILL_DELETE,
        desktop_only::SKILL_IMPORT,
        "agent.catalog",
        "agent.create",
        "agent.reset",
        "acp.registry.prepare",
        desktop_only::AGENT_DELETE,
        desktop_only::AGENT_PROBE,
        desktop_only::ACP_REGISTRY_LIST,
        desktop_only::ACP_REGISTRY_INSTALL,
        desktop_only::ACP_REGISTRY_UNINSTALL,
        desktop_only::AGENT_AUTH_START,
        desktop_only::AGENT_AUTH_STATUS,
        desktop_only::AGENT_AUTH_RESPOND,
        desktop_only::AGENT_AUTH_CANCEL,
        desktop_only::AGENT_AUTH_LOGOUT,
    ];
    for method in forbidden_methods {
        match mobile.call_raw(method, Some(json!({}))).await {
            RpcMessage::Failure(fail) => {
                assert_eq!(
                    fail.error.code,
                    ErrorCode::Forbidden,
                    "Mobile `{method}` must return FORBIDDEN"
                );
            }
            other => panic!("expected FORBIDDEN for mobile `{method}`, got {other:?}"),
        }
    }

    remote.close();
    host.shutdown().await;
    mock_mcp_task.abort();
    mock_registry_task.abort();
}
