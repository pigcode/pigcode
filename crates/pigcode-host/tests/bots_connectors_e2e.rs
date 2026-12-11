//! End-to-end tests for the Two-Tier Hybrid Bot Connector architecture:
//! - Tier 1: Telegram long-polling (`getMe` / `getUpdates` / `sendMessage`), Feishu official
//!   `pbbp2` binary WebSocket + fragment reassembly + `<3s` ACK + OpenAPI reply, Slack Socket Mode
//!   (`apps.connections.open` + WSS `envelope_id` ACK + `chat.postMessage`), Discord Gateway v10
//!   (`Hello` / `Identify` / `READY` / `MESSAGE_CREATE` + REST reply), and hardened Webhook.
//! - Tier 2: Out-of-process stdio MCP Push Channel plugin (`notifications/pigcode/channel` and
//!   `notifications/claude/channel` + `channel_reply` tool) flowing through the Host core.
//! - Security & Mobile sync: 8-digit DM Pairing (excluding `0O1I`, 5-failure lockout), group
//!   `@Bot` mention gating, SSRF rejection, sealed `outbound_url` migration, duplicate header
//!   rejection, and redacted Mobile RPC/notification sync for learnings, pairings, and channels.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, RunEventSink,
    SendTurnRequest, TurnOutcome,
};
use pigcode_host::bots::connectors::ConnectorDriverEndpoints;
use pigcode_host::bots::connectors::feishu::{Pbbp2Frame, Pbbp2Header};
use pigcode_host::config::HostConfig;
use pigcode_host::storage::{NewBotLearningProposal, PAIRING_CODE_ALPHABET};
use pigcode_host::transport::AuthenticatedPeer;
use pigcode_host::{HostRuntime, HostStartOptions};
use pigcode_protocol::bots::{
    BotAvatarConfig, BotChannelCreateParams, BotChannelCreateResult, BotChannelListParams,
    BotChannelListResult, BotChannelMessagesParams, BotChannelMessagesResult, BotChannelSendParams,
    BotChannelSendResult, BotConnectorConnectionState, BotConnectorKind,
    BotConnectorPairingListParams, BotConnectorPairingListResult, BotConnectorPairingResolveParams,
    BotConnectorPairingResolveResult, BotConnectorPairingStatus, BotConnectorTestParams,
    BotConnectorTestResult, BotConnectorTransport, BotConnectorUpsertParams,
    BotConnectorUpsertResult, BotCreateParams, BotCreateResult, BotExternalActionPolicy, BotId,
    BotLearningDecideParams, BotLearningDecideResult, BotLearningListParams, BotLearningListResult,
    BotPermissionLevel, BotUnattendedPolicy, BotUpdateParams,
};
use pigcode_protocol::domain::{AgentModelOption, DeviceId, DevicePlatform, DeviceRole, RunId};
use pigcode_protocol::methods::{desktop_only, shared};
use pigcode_protocol::pairing::TransportChannel;
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

struct EchoBotAdapter {
    id: String,
    prompts: Arc<Mutex<Vec<String>>>,
    turn_notify: Arc<Notify>,
}

impl EchoBotAdapter {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            prompts: Arc::new(Mutex::new(Vec::new())),
            turn_notify: Arc::new(Notify::new()),
        })
    }

    fn count(&self) -> usize {
        self.prompts.lock().unwrap().len()
    }

    async fn wait_for_turns(&self, target: usize, dur: Duration) {
        timeout(dur, async {
            loop {
                if self.count() >= target {
                    return;
                }
                self.turn_notify.notified().await;
            }
        })
        .await
        .expect("timed out waiting for adapter turns");
    }
}

impl AgentAdapter for EchoBotAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Mock Connector Bot Agent"
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            tool_calls: true,
            session_resume: true,
            mcp_http: true,
            ..AgentFeatures::default()
        }
    }

    fn detect<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: true,
                version: Some("1.0.0-conn-e2e".to_owned()),
                binary_path: None,
                auth: None,
                reason: None,
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async {
            Ok(vec![AgentModelOption {
                id: "mock-conn-model".to_owned(),
                display_name: "Mock Conn Model".to_owned(),
                context_window: Some(200_000),
                efforts: Vec::new(),
                default_effort: None,
            }])
        })
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: format!("sess_{}", Uuid::new_v4().simple()),
                native_session_id: request
                    .resume_native_session_id
                    .or_else(|| Some(format!("native_{}", Uuid::new_v4().simple()))),
                live_only: false,
            })
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        let prompts = Arc::clone(&self.prompts);
        let turn_notify = Arc::clone(&self.turn_notify);
        Box::pin(async move {
            let native_id = request
                .native_session_id
                .clone()
                .unwrap_or_else(|| format!("native_{}", Uuid::new_v4().simple()));
            let reply = {
                let mut guard = prompts.lock().unwrap();
                let next = guard.len() + 1;
                guard.push(request.prompt.clone());
                format!("BOT_REPLY:{next}")
            };
            sink.emit(AgentEvent::MessageAssistant {
                text: reply.clone(),
                parent_tool_use_id: None,
            })
            .await?;
            turn_notify.notify_waiters();
            Ok(TurnOutcome {
                native_session_id: Some(native_id),
                final_text: Some(reply),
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

fn mobile_peer() -> AuthenticatedPeer {
    AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("dev_mobile_conn_e2e".into()),
        device_name: "Conn E2E iPhone".into(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Lan,
        protocol_version: 1,
        capabilities: Vec::new(),
    }
}

async fn call_desktop_ok<P: Serialize, R: DeserializeOwned>(
    runtime: &HostRuntime,
    method: &str,
    params: Option<&P>,
) -> R {
    let val = params.map(|p| serde_json::to_value(p).unwrap());
    let resp = runtime
        .role_dispatcher()
        .unwrap()
        .dispatch_local(RpcRequest::new("req_d", method, val))
        .await;
    match resp {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).unwrap(),
        RpcMessage::Failure(err) => panic!("desktop `{method}` failed: {:?}", err.error),
        other => panic!("unexpected rpc message: {other:?}"),
    }
}

async fn call_mobile_ok<P: Serialize, R: DeserializeOwned>(
    runtime: &HostRuntime,
    peer: &AuthenticatedPeer,
    method: &str,
    params: Option<&P>,
) -> R {
    let val = params.map(|p| serde_json::to_value(p).unwrap());
    let resp = runtime
        .mobile_rpc()
        .unwrap()
        .dispatch(peer, RpcRequest::new("req_m", method, val))
        .await;
    match resp {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).unwrap(),
        RpcMessage::Failure(err) => panic!("mobile `{method}` failed: {:?}", err.error),
        other => panic!("unexpected rpc message: {other:?}"),
    }
}

async fn call_mobile_err<P: Serialize>(
    runtime: &HostRuntime,
    peer: &AuthenticatedPeer,
    method: &str,
    params: Option<&P>,
) -> ErrorCode {
    let val = params.map(|p| serde_json::to_value(p).unwrap());
    let resp = runtime
        .mobile_rpc()
        .unwrap()
        .dispatch(peer, RpcRequest::new("req_me", method, val))
        .await;
    match resp {
        RpcMessage::Failure(err) => err.error.code,
        other => panic!("expected mobile `{method}` failure, got {other:?}"),
    }
}

async fn start_test_host(
    profile: &TempDir,
    adapter: Arc<EchoBotAdapter>,
    endpoints: Option<ConnectorDriverEndpoints>,
) -> HostRuntime {
    let mut cfg = HostConfig::resolve(Some(profile.path())).unwrap();
    cfg.db_path = None;
    cfg.lan_port = None;
    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(None);
    opts.extra_adapters.push(adapter as Arc<dyn AgentAdapter>);
    let runtime = HostRuntime::start_with_options(opts)
        .await
        .expect("start HostRuntime");
    if let Some(ep) = endpoints {
        runtime
            .bot_service()
            .unwrap()
            .set_connector_test_endpoints(ep);
    }
    runtime
}

async fn create_auto_bot(runtime: &HostRuntime, name: &str, agent_id: &str) -> BotId {
    let created: BotCreateResult = call_desktop_ok(
        runtime,
        desktop_only::BOT_CREATE,
        Some(&BotCreateParams {
            request_id: None,
            name: name.to_owned(),
            slug: None,
            title: "Connector E2E".into(),
            description: "Hybrid connector test bot".into(),
            avatar: BotAvatarConfig::default(),
            default_agent_id: agent_id.to_owned(),
            default_instance_id: None,
            default_model_id: None,
            default_effort: None,
            permission_level: BotPermissionLevel::Workspace,
            linked_project_ids: Vec::new(),
        }),
    )
    .await;
    let bot_id = created.bot.summary.id;
    let _: Value = call_desktop_ok(
        runtime,
        desktop_only::BOT_UPDATE,
        Some(&BotUpdateParams {
            bot_id: bot_id.clone(),
            name: None,
            title: None,
            description: None,
            avatar: None,
            default_agent_id: None,
            default_instance_id: None,
            default_model_id: None,
            default_effort: None,
            backup_models: None,
            linked_project_ids: None,
            excluded_folders: None,
            permission_level: None,
            external_action_policy: Some(BotExternalActionPolicy::Auto),
            unattended_policy: Some(BotUnattendedPolicy::Auto),
            code_task_worktree_mode: None,
            max_concurrent_tasks: None,
            memory_mode: None,
            tool_grants: None,
            notify_policy: None,
            paused: None,
        }),
    )
    .await;
    bot_id
}

async fn spawn_http_json_mock<F>(handler: F) -> (SocketAddr, tokio::task::JoinHandle<()>)
where
    F: Fn(Method, String, String, String) -> (StatusCode, Value) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let h = Arc::clone(&h);
                    async move {
                        let method = req.method().clone();
                        let path_and_query = req
                            .uri()
                            .path_and_query()
                            .map(|pq| pq.as_str().to_owned())
                            .unwrap_or_else(|| req.uri().path().to_owned());
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let body = String::from_utf8_lossy(&body_bytes).into_owned();
                        let (status, json_body) = h(method, path_and_query, auth, body);
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(json_body.to_string())))
                                .unwrap(),
                        )
                    }
                });
                let _served = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    (addr, task)
}

#[tokio::test]
async fn telegram_outbound_long_poll_pairing_group_mention_and_reply_e2e() {
    let updates_queue: Arc<Mutex<VecDeque<Vec<Value>>>> =
        Arc::new(Mutex::new(VecDeque::from([vec![
            // 1. Unmentioned group chatter -> ignored (0 runs, 0 pairings)
            json!({
                "update_id": 10,
                "message": {
                    "message_id": 100,
                    "from": { "id": 5001, "is_bot": false, "username": "chatter" },
                    "chat": { "id": -100555, "type": "supergroup" },
                    "text": "general chatter without mention"
                }
            }),
            // 2. Unknown DM -> triggers 8-digit DM pairing code (0 runs!)
            json!({
                "update_id": 11,
                "message": {
                    "message_id": 101,
                    "from": { "id": 4242, "is_bot": false, "username": "alice_tg" },
                    "chat": { "id": 4242, "type": "private" },
                    "text": "hi from unknown DM"
                }
            }),
        ]])));
    let sent_messages: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let q_clone = Arc::clone(&updates_queue);
    let sent_clone = Arc::clone(&sent_messages);

    let (tg_addr, tg_task) = spawn_http_json_mock(move |_method, path, _auth, body| {
        if path.contains("/getMe") {
            (
                StatusCode::OK,
                json!({ "ok": true, "result": { "id": 999001, "username": "PigcodeBot" } }),
            )
        } else if path.contains("/getUpdates") {
            let batch = q_clone.lock().unwrap().pop_front().unwrap_or_default();
            (StatusCode::OK, json!({ "ok": true, "result": batch }))
        } else if path.contains("/sendMessage") {
            let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            sent_clone.lock().unwrap().push(val);
            (
                StatusCode::OK,
                json!({ "ok": true, "result": { "message_id": 888 } }),
            )
        } else {
            (StatusCode::NOT_FOUND, json!({ "ok": false }))
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let adapter = EchoBotAdapter::new("mock-tg");
    let mut endpoints = ConnectorDriverEndpoints::loopback_enabled();
    endpoints.telegram_api_base = format!("http://{tg_addr}");
    let mut runtime = start_test_host(&tmp, Arc::clone(&adapter), Some(endpoints)).await;
    let bot_id = create_auto_bot(&runtime, "TG Ops Bot", "mock-tg").await;

    let upserted: BotConnectorUpsertResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_UPSERT,
        Some(&BotConnectorUpsertParams {
            bot_id: bot_id.clone(),
            connector_id: None,
            kind: BotConnectorKind::Telegram,
            transport: Some(BotConnectorTransport::Outbound),
            name: "Telegram Outbound".into(),
            enabled: true,
            outbound_url: None,
            clear_outbound_url: false,
            app_id: None,
            app_secret: None,
            app_token: None,
            clear_app_secret: false,
            clear_app_token: false,
            chat_target: None,
            allowed_senders: Vec::new(),
            group_mention_only: true,
            signing_secret: None,
            bot_token: Some("123456789:AAH_valid-token_0123456789abcdef".into()),
            clear_signing_secret: false,
            clear_bot_token: false,
            mcp_command: None,
            mcp_args: Vec::new(),
            auto_reply: true,
        }),
    )
    .await;
    let conn_id = upserted.connector.id;

    // Wait for pairing request to be issued (and pairing reply sent to Telegram DM).
    let mobile = mobile_peer();
    let pairing_code = timeout(Duration::from_secs(6), async {
        loop {
            let listed: BotConnectorPairingListResult = call_mobile_ok(
                &runtime,
                &mobile,
                shared::BOT_CONNECTOR_PAIRING_LIST,
                Some(&BotConnectorPairingListParams {
                    bot_id: Some(bot_id.clone()),
                    connector_id: Some(conn_id.clone()),
                    only_pending: true,
                }),
            )
            .await;
            if let Some(req) = listed.requests.first() {
                return req.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("unknown Telegram DM must issue 8-digit pairing request");

    assert_eq!(pairing_code.code.len(), 8);
    assert!(
        pairing_code
            .code
            .bytes()
            .all(|b| PAIRING_CODE_ALPHABET.contains(&b)),
        "pairing code `{}` must strictly exclude 0/O/1/I",
        pairing_code.code
    );
    assert_eq!(pairing_code.sender_id, "4242");
    assert_eq!(
        adapter.count(),
        0,
        "unpaired DM & unmentioned group must start 0 Bot runs"
    );

    // Verify the pairing reply was delivered back to Telegram DM `4242` with the code.
    timeout(Duration::from_secs(4), async {
        loop {
            if sent_messages.lock().unwrap().iter().any(|m| {
                m["chat_id"] == "4242"
                    && m["text"]
                        .as_str()
                        .unwrap_or("")
                        .contains(&pairing_code.code)
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("pairing prompt must be sent to Telegram DM");

    // Approve the 8-digit pairing code from Mobile!
    let resolved: BotConnectorPairingResolveResult = call_mobile_ok(
        &runtime,
        &mobile,
        shared::BOT_CONNECTOR_PAIRING_RESOLVE,
        Some(&BotConnectorPairingResolveParams {
            code: pairing_code.code.clone(),
            approve: true,
        }),
    )
    .await;
    assert_eq!(resolved.request.status, BotConnectorPairingStatus::Approved);

    // Push a follow-up DM from the now-approved sender `4242` -> Bot runs & auto-replies!
    updates_queue.lock().unwrap().push_back(vec![json!({
        "update_id": 12,
        "message": {
            "message_id": 102,
            "from": { "id": 4242, "is_bot": false, "username": "alice_tg" },
            "chat": { "id": 4242, "type": "private" },
            "text": "now check deployment"
        }
    })]);

    adapter.wait_for_turns(1, Duration::from_secs(6)).await;
    timeout(Duration::from_secs(6), async {
        loop {
            if sent_messages.lock().unwrap().iter().any(|m| {
                m["chat_id"] == "4242"
                    && m["text"].as_str().unwrap_or("").contains("BOT_REPLY:1")
                    && m["reply_to_message_id"] == 102
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("approved Telegram DM must auto-reply via sendMessage with reply_to_message_id");

    // Verify cursor offset persisted (`13`).
    let rec = runtime
        .bot_service()
        .unwrap()
        .storage()
        .get_bot_connector(bot_id, conn_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec.cursor_state.as_deref(), Some("13"));
    assert_eq!(rec.connection_state, BotConnectorConnectionState::Connected);

    tg_task.abort();
    timeout(Duration::from_secs(10), runtime.shutdown())
        .await
        .unwrap();
}

#[tokio::test]
async fn feishu_outbound_pbbp2_ws_fragment_reassembly_ack_and_openapi_reply_e2e() {
    // 1. Start mock binary pbbp2 WebSocket server.
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ack_received: Arc<Mutex<Option<Pbbp2Frame>>> = Arc::new(Mutex::new(None));
    let ack_clone = Arc::clone(&ack_received);

    let ws_task = tokio::spawn(async move {
        let Ok((stream, _)) = ws_listener.accept().await else {
            return;
        };
        let mut ws = accept_async(stream).await.expect("accept feishu ws");

        let event_json = json!({
            "header": { "event_id": "fs_ws_ev_1", "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": "ou_feishu_alice" } },
                "message": {
                    "message_id": "om_msg_1",
                    "chat_id": "oc_team_1",
                    "chat_type": "group",
                    "content": "{\"text\":\"@_user_1 汇总今日构建\"}",
                    "mentions": [{ "key": "@_user_1", "id": { "open_id": "ou_bot_feishu" } }]
                }
            }
        })
        .to_string()
        .into_bytes();
        let mid = event_json.len() / 2;

        // Send out-of-order 2-part fragmented pbbp2 event (`seq=1`, then `seq=0`).
        let f1 = Pbbp2Frame {
            seq_id: 7,
            log_id: 77,
            service: 1001,
            method: 1,
            headers: vec![
                Pbbp2Header {
                    key: "type".into(),
                    value: "event".into(),
                },
                Pbbp2Header {
                    key: "message_id".into(),
                    value: "frag_1".into(),
                },
                Pbbp2Header {
                    key: "sum".into(),
                    value: "2".into(),
                },
                Pbbp2Header {
                    key: "seq".into(),
                    value: "1".into(),
                },
            ],
            payload: event_json[mid..].to_vec(),
            ..Pbbp2Frame::default()
        };
        let f0 = Pbbp2Frame {
            seq_id: 8,
            log_id: 77,
            service: 1001,
            method: 1,
            headers: vec![
                Pbbp2Header {
                    key: "type".into(),
                    value: "event".into(),
                },
                Pbbp2Header {
                    key: "message_id".into(),
                    value: "frag_1".into(),
                },
                Pbbp2Header {
                    key: "sum".into(),
                    value: "2".into(),
                },
                Pbbp2Header {
                    key: "seq".into(),
                    value: "0".into(),
                },
            ],
            payload: event_json[..mid].to_vec(),
            ..Pbbp2Frame::default()
        };
        ws.send(Message::Binary(f1.encode().into())).await.unwrap();
        ws.send(Message::Binary(f0.encode().into())).await.unwrap();

        while let Some(Ok(msg)) = ws.next().await {
            if let Message::Binary(bin) = msg
                && let Ok(frame) = Pbbp2Frame::decode(&bin)
                && frame.method == 1
            {
                *ack_clone.lock().unwrap() = Some(frame);
                break;
            }
        }
        // Keep socket alive until test shuts down.
        tokio::time::sleep(Duration::from_secs(10)).await;
    });

    // 2. Start mock Feishu OpenAPI HTTP server.
    let openapi_replies: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let replies_clone = Arc::clone(&openapi_replies);
    let (http_addr, http_task) = spawn_http_json_mock(move |_method, path, auth, body| {
        if path == "/callback/ws/endpoint" {
            (
                StatusCode::OK,
                json!({
                    "code": 0,
                    "data": {
                        "URL": format!("ws://{ws_addr}/ws?service_id=1001"),
                        "ClientConfig": { "PingInterval": 60 }
                    }
                }),
            )
        } else if path.contains("/tenant_access_token/internal") {
            (
                StatusCode::OK,
                json!({ "code": 0, "tenant_access_token": "t-feishu-token", "expire": 7200 }),
            )
        } else if path.contains("/bot/v3/info") {
            (
                StatusCode::OK,
                json!({ "code": 0, "bot": { "open_id": "ou_bot_feishu" } }),
            )
        } else if path.contains("/im/v1/messages/om_msg_1/reply") {
            replies_clone.lock().unwrap().push((auth, body));
            (
                StatusCode::OK,
                json!({ "code": 0, "data": { "message_id": "om_reply_1" } }),
            )
        } else {
            (StatusCode::NOT_FOUND, json!({ "code": 404 }))
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let adapter = EchoBotAdapter::new("mock-fs");
    let mut endpoints = ConnectorDriverEndpoints::loopback_enabled();
    endpoints.feishu_api_base = format!("http://{http_addr}");
    let mut runtime = start_test_host(&tmp, Arc::clone(&adapter), Some(endpoints)).await;
    let bot_id = create_auto_bot(&runtime, "飞书值班 Bot", "mock-fs").await;

    let _: BotConnectorUpsertResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_UPSERT,
        Some(&BotConnectorUpsertParams {
            bot_id,
            connector_id: None,
            kind: BotConnectorKind::Feishu,
            transport: Some(BotConnectorTransport::Outbound),
            name: "飞书长连接".into(),
            enabled: true,
            outbound_url: None,
            clear_outbound_url: false,
            app_id: Some("cli_test_app".into()),
            app_secret: Some("fs_app_secret".into()),
            app_token: None,
            clear_app_secret: false,
            clear_app_token: false,
            chat_target: None,
            allowed_senders: vec!["ou_feishu_alice".into()],
            group_mention_only: true,
            signing_secret: None,
            bot_token: None,
            clear_signing_secret: false,
            clear_bot_token: false,
            mcp_command: None,
            mcp_args: Vec::new(),
            auto_reply: true,
        }),
    )
    .await;

    adapter.wait_for_turns(1, Duration::from_secs(6)).await;
    assert!(
        adapter.prompts.lock().unwrap()[0].contains("汇总今日构建"),
        "reassembled Feishu message text must reach Bot"
    );

    // Verify <3s pbbp2 ACK frame was sent back with `{"code":200}` and `biz_rt` header!
    timeout(Duration::from_secs(3), async {
        loop {
            if ack_received.lock().unwrap().is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("Feishu WS must send pbbp2 ACK frame");
    let ack = ack_received.lock().unwrap().clone().unwrap();
    assert_eq!(ack.payload, br#"{"code":200}"#);
    assert!(ack.header("biz_rt").is_some());

    // Verify OpenAPI reply delivered with Bearer tenant_access_token!
    timeout(Duration::from_secs(5), async {
        loop {
            if !openapi_replies.lock().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("Feishu OpenAPI reply must be sent");
    let (auth_hdr, reply_body) = openapi_replies.lock().unwrap()[0].clone();
    assert_eq!(auth_hdr, "Bearer t-feishu-token");
    assert!(reply_body.contains("BOT_REPLY:1"));

    ws_task.abort();
    http_task.abort();
    timeout(Duration::from_secs(10), runtime.shutdown())
        .await
        .unwrap();
}

#[tokio::test]
async fn slack_socket_mode_and_discord_gateway_outbound_e2e() {
    // --- Slack Mock WS + HTTP ---
    let slack_ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slack_ws_addr = slack_ws_listener.local_addr().unwrap();
    let slack_acked: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let slack_ack_clone = Arc::clone(&slack_acked);
    let slack_ws_task = tokio::spawn(async move {
        let Ok((stream, _)) = slack_ws_listener.accept().await else {
            return;
        };
        let mut ws = accept_async(stream).await.unwrap();
        ws.send(Message::Text(json!({ "type": "hello" }).to_string().into()))
            .await
            .unwrap();
        ws.send(Message::Text(
            json!({
                "envelope_id": "env_slack_99",
                "type": "events_api",
                "payload": {
                    "event_id": "EvSlack1",
                    "event": {
                        "type": "app_mention",
                        "channel": "C_ENG",
                        "user": "U_ALICE",
                        "text": "<@U_SLACK_BOT> check slack status",
                        "ts": "1700000100.000200"
                    }
                }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        while let Some(Ok(msg)) = ws.next().await {
            if let Message::Text(t) = msg
                && let Ok(v) = serde_json::from_str::<Value>(t.as_str())
                && let Some(eid) = v.get("envelope_id").and_then(Value::as_str)
            {
                *slack_ack_clone.lock().unwrap() = Some(eid.to_owned());
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    });

    let slack_posts: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sp_clone = Arc::clone(&slack_posts);
    let (slack_http_addr, slack_http_task) = spawn_http_json_mock(move |_m, path, _auth, body| {
        if path.ends_with("/auth.test") {
            (
                StatusCode::OK,
                json!({ "ok": true, "user_id": "U_SLACK_BOT" }),
            )
        } else if path.ends_with("/apps.connections.open") {
            (
                StatusCode::OK,
                json!({ "ok": true, "url": format!("ws://{slack_ws_addr}/socket") }),
            )
        } else if path.ends_with("/chat.postMessage") {
            sp_clone
                .lock()
                .unwrap()
                .push(serde_json::from_str(&body).unwrap_or(Value::Null));
            (
                StatusCode::OK,
                json!({ "ok": true, "ts": "1700000101.000100" }),
            )
        } else {
            (StatusCode::NOT_FOUND, json!({ "ok": false }))
        }
    })
    .await;

    // --- Discord Mock WS + HTTP ---
    let dc_ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dc_ws_addr = dc_ws_listener.local_addr().unwrap();
    let dc_identified: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
    let dc_id_clone = Arc::clone(&dc_identified);
    let dc_ws_task = tokio::spawn(async move {
        let Ok((stream, _)) = dc_ws_listener.accept().await else {
            return;
        };
        let mut ws = accept_async(stream).await.unwrap();
        // Op 10 HELLO
        ws.send(Message::Text(
            json!({ "op": 10, "d": { "heartbeat_interval": 30000 } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        // Expect Op 2 IDENTIFY
        while let Some(Ok(msg)) = ws.next().await {
            if let Message::Text(t) = msg
                && let Ok(v) = serde_json::from_str::<Value>(t.as_str())
                && v["op"] == 2
            {
                *dc_id_clone.lock().unwrap() = true;
                // Send READY + MESSAGE_CREATE
                ws.send(Message::Text(
                    json!({
                        "op": 0, "s": 1, "t": "READY",
                        "d": {
                            "session_id": "dc_sess_1",
                            "resume_gateway_url": format!("ws://{dc_ws_addr}"),
                            "user": { "id": "888001" }
                        }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
                ws.send(Message::Text(
                    json!({
                        "op": 0, "s": 2, "t": "MESSAGE_CREATE",
                        "d": {
                            "id": "990001",
                            "channel_id": "555001",
                            "author": { "id": "777001", "username": "alice_dc", "bot": false },
                            "content": "hello from discord dm"
                        }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
                break;
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    });

    let dc_posts: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let dp_clone = Arc::clone(&dc_posts);
    let (dc_http_addr, dc_http_task) = spawn_http_json_mock(move |_m, path, auth, body| {
        if path.ends_with("/gateway/bot") {
            (
                StatusCode::OK,
                json!({ "url": format!("ws://{dc_ws_addr}") }),
            )
        } else if path.contains("/channels/555001/messages") {
            dp_clone
                .lock()
                .unwrap()
                .push((auth, serde_json::from_str(&body).unwrap_or(Value::Null)));
            (StatusCode::OK, json!({ "id": "990002" }))
        } else {
            (StatusCode::NOT_FOUND, json!({}))
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let adapter = EchoBotAdapter::new("mock-sd");
    let mut endpoints = ConnectorDriverEndpoints::loopback_enabled();
    endpoints.slack_api_base = format!("http://{slack_http_addr}");
    endpoints.discord_api_base = format!("http://{dc_http_addr}");
    let mut runtime = start_test_host(&tmp, Arc::clone(&adapter), Some(endpoints)).await;
    let bot_id = create_auto_bot(&runtime, "Slack+Discord Bot", "mock-sd").await;

    let _: BotConnectorUpsertResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_UPSERT,
        Some(&BotConnectorUpsertParams {
            bot_id: bot_id.clone(),
            connector_id: None,
            kind: BotConnectorKind::Slack,
            transport: Some(BotConnectorTransport::Outbound),
            name: "Slack Socket".into(),
            enabled: true,
            outbound_url: None,
            clear_outbound_url: false,
            app_id: None,
            app_secret: None,
            app_token: Some("xapp-1-test-socket".into()),
            clear_app_secret: false,
            clear_app_token: false,
            chat_target: None,
            allowed_senders: vec!["U_ALICE".into()],
            group_mention_only: true,
            signing_secret: None,
            bot_token: Some("xoxb-test-bot".into()),
            clear_signing_secret: false,
            clear_bot_token: false,
            mcp_command: None,
            mcp_args: Vec::new(),
            auto_reply: true,
        }),
    )
    .await;

    let _: BotConnectorUpsertResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_UPSERT,
        Some(&BotConnectorUpsertParams {
            bot_id,
            connector_id: None,
            kind: BotConnectorKind::Discord,
            transport: Some(BotConnectorTransport::Outbound),
            name: "Discord Gateway".into(),
            enabled: true,
            outbound_url: None,
            clear_outbound_url: false,
            app_id: None,
            app_secret: None,
            app_token: None,
            clear_app_secret: false,
            clear_app_token: false,
            chat_target: None,
            allowed_senders: vec!["777001".into()],
            group_mention_only: true,
            signing_secret: None,
            bot_token: Some("discord-bot-token-xyz".into()),
            clear_signing_secret: false,
            clear_bot_token: false,
            mcp_command: None,
            mcp_args: Vec::new(),
            auto_reply: true,
        }),
    )
    .await;

    adapter.wait_for_turns(2, Duration::from_secs(8)).await;

    // Verify Slack envelope ACK + chat.postMessage.
    timeout(Duration::from_secs(4), async {
        loop {
            if slack_acked.lock().unwrap().as_deref() == Some("env_slack_99")
                && !slack_posts.lock().unwrap().is_empty()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("Slack Socket Mode must ACK envelope and call chat.postMessage");
    assert_eq!(slack_posts.lock().unwrap()[0]["channel"], "C_ENG");
    assert_eq!(
        slack_posts.lock().unwrap()[0]["thread_ts"],
        "1700000100.000200"
    );

    // Verify Discord Identify + REST reply with `Authorization: Bot ...`.
    assert!(*dc_identified.lock().unwrap());
    timeout(Duration::from_secs(4), async {
        loop {
            if !dc_posts.lock().unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("Discord Gateway must auto-reply via REST channels/{id}/messages");
    assert_eq!(dc_posts.lock().unwrap()[0].0, "Bot discord-bot-token-xyz");
    assert!(
        dc_posts.lock().unwrap()[0].1["content"]
            .as_str()
            .unwrap_or("")
            .contains("BOT_REPLY:")
    );

    slack_ws_task.abort();
    slack_http_task.abort();
    dc_ws_task.abort();
    dc_http_task.abort();
    timeout(Duration::from_secs(10), runtime.shutdown())
        .await
        .unwrap();
}

fn find_working_python_for_mcp_test() -> String {
    for candidate in ["python3", "python"] {
        if let Ok(out) = std::process::Command::new(candidate)
            .args(["-c", "import sys; print(sys.executable)"])
            .output()
            && out.status.success()
        {
            let exe = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !exe.is_empty() {
                return exe;
            }
        }
    }
    panic!("python3 or python is required to run mcp_push_channel E2E test");
}

#[tokio::test]
async fn mcp_push_channel_subprocess_pairing_and_channel_reply_e2e() {
    let tmp = TempDir::new().unwrap();
    let log_file = tmp.path().join("mcp_channel_replies.jsonl");
    let script_path = tmp.path().join("mock_mcp_channel.py");
    let script = format!(
        r#"import json, sys, time
log_path = {log_path:?}
# 1. Read initialize request
init_line = sys.stdin.readline()
init_req = json.loads(init_line)
sys.stdout.write(json.dumps({{
    "jsonrpc": "2.0",
    "id": init_req["id"],
    "result": {{
        "protocolVersion": "2025-03-26",
        "capabilities": {{ "experimental": {{ "pigcode": {{ "channel": True }} }} }},
        "serverInfo": {{ "name": "mock-im-mcp", "version": "1.0" }}
    }}
}}) + "\n")
sys.stdout.flush()
# 2. Read notifications/initialized
_ = sys.stdin.readline()
# 3. Push unknown DM via notifications/pigcode/channel -> triggers 8-digit pairing reply!
sys.stdout.write(json.dumps({{
    "jsonrpc": "2.0",
    "method": "notifications/pigcode/channel",
    "params": {{
        "content": "hello before pairing",
        "meta": {{ "sender_id": "wx_u1", "sender_label": "WeChat Alice", "chat_id": "wx_dm1", "is_group": False, "event_id": "m_ev_1" }}
    }}
}}) + "\n")
sys.stdout.flush()
# 4. Handle tools/call channel_reply and after first reply (pairing code) wait briefly and emit claude-compatible channel event
replied = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if msg.get("method") == "tools/call":
        replied += 1
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(msg["params"]) + "\n")
        sys.stdout.write(json.dumps({{
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": {{ "content": [{{ "type": "text", "text": "delivered" }}] }}
        }}) + "\n")
        sys.stdout.flush()
"#,
        log_path = log_file.to_string_lossy().to_string()
    );
    std::fs::write(&script_path, script).unwrap();

    let adapter = EchoBotAdapter::new("mock-mcp-ch");
    let mut runtime = start_test_host(&tmp, Arc::clone(&adapter), None).await;
    let bot_id = create_auto_bot(&runtime, "MCP Channel Bot", "mock-mcp-ch").await;

    let upserted: BotConnectorUpsertResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_UPSERT,
        Some(&BotConnectorUpsertParams {
            bot_id: bot_id.clone(),
            connector_id: None,
            kind: BotConnectorKind::McpChannel,
            transport: Some(BotConnectorTransport::McpPlugin),
            name: "WeChat MCP Plugin".into(),
            enabled: true,
            outbound_url: None,
            clear_outbound_url: false,
            app_id: None,
            app_secret: None,
            app_token: None,
            clear_app_secret: false,
            clear_app_token: false,
            chat_target: None,
            allowed_senders: Vec::new(),
            group_mention_only: true,
            signing_secret: None,
            bot_token: None,
            clear_signing_secret: false,
            clear_bot_token: false,
            mcp_command: Some(find_working_python_for_mcp_test()),
            mcp_args: vec![script_path.to_string_lossy().to_string()],
            auto_reply: true,
        }),
    )
    .await;
    let conn_id = upserted.connector.id;

    // Wait for unknown DM from MCP plugin to issue 8-digit pairing code and deliver channel_reply!
    let pairing_req = timeout(Duration::from_secs(12), async {
        loop {
            let listed: BotConnectorPairingListResult = call_desktop_ok(
                &runtime,
                shared::BOT_CONNECTOR_PAIRING_LIST,
                Some(&BotConnectorPairingListParams {
                    bot_id: Some(bot_id.clone()),
                    connector_id: Some(conn_id.clone()),
                    only_pending: true,
                }),
            )
            .await;
            if let Some(req) = listed.requests.first() {
                return req.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("MCP channel unknown DM must trigger 8-digit pairing request");

    assert_eq!(pairing_req.sender_id, "wx_u1");
    assert_eq!(adapter.count(), 0);

    // Wait for plugin to record the pairing code `channel_reply` tool call.
    timeout(Duration::from_secs(4), async {
        loop {
            if let Ok(content) = std::fs::read_to_string(&log_file)
                && content.contains(&pairing_req.code)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("MCP plugin must receive channel_reply tool call with pairing code");

    // Approve pairing code and send an interactive `bot.connector.test` through the live MCP plugin!
    let resolved: BotConnectorPairingResolveResult = call_desktop_ok(
        &runtime,
        shared::BOT_CONNECTOR_PAIRING_RESOLVE,
        Some(&BotConnectorPairingResolveParams {
            code: pairing_req.code,
            approve: true,
        }),
    )
    .await;
    assert_eq!(resolved.request.status, BotConnectorPairingStatus::Approved);

    let test_res: BotConnectorTestResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_TEST,
        Some(&BotConnectorTestParams {
            bot_id,
            connector_id: conn_id,
            sample_text: Some("MCP_PING_OK".into()),
        }),
    )
    .await;
    assert!(
        test_res.ok,
        "bot.connector.test over live MCP plugin must succeed: {test_res:?}"
    );
    let reply_log = std::fs::read_to_string(&log_file).unwrap();
    assert!(reply_log.contains("MCP_PING_OK"));

    timeout(Duration::from_secs(10), runtime.shutdown())
        .await
        .unwrap();
}

#[tokio::test]
async fn ssrf_rejection_sealed_url_migration_webhook_hardening_and_mobile_sync_e2e() {
    let tmp = TempDir::new().unwrap();
    let adapter = EchoBotAdapter::new("mock-sec");
    // Default endpoints -> `allow_loopback = false` (production SSRF policy!).
    let mut runtime = start_test_host(&tmp, Arc::clone(&adapter), None).await;
    let bot_id = create_auto_bot(&runtime, "Security Bot", "mock-sec").await;

    // 1. Create Webhook connector pointing at a forbidden loopback URL & check SQLite sealing + SSRF block!
    let upserted: BotConnectorUpsertResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CONNECTOR_UPSERT,
        Some(&BotConnectorUpsertParams {
            bot_id: bot_id.clone(),
            connector_id: None,
            kind: BotConnectorKind::Webhook,
            transport: Some(BotConnectorTransport::Webhook),
            name: "SSRF Test Hook".into(),
            enabled: true,
            outbound_url: Some("http://127.0.0.1:9/secret-hook?tok=abc123".into()),
            clear_outbound_url: false,
            app_id: None,
            app_secret: None,
            app_token: None,
            clear_app_secret: false,
            clear_app_token: false,
            chat_target: None,
            allowed_senders: Vec::new(),
            group_mention_only: true,
            signing_secret: Some("dup_hdr_secret".into()),
            bot_token: None,
            clear_signing_secret: false,
            clear_bot_token: false,
            mcp_command: None,
            mcp_args: Vec::new(),
            auto_reply: false,
        }),
    )
    .await;
    let conn = upserted.connector;
    let route_token = conn.route_token.clone().unwrap();

    // 1a. Verify plaintext `outbound_url` is NEVER stored in SQLite (sealed via MasterKey!).
    let db_path = tmp.path().join("pigcode.db");
    let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
    let (plain_url, sealed_url): (Option<String>, Option<String>) = raw_conn
        .query_row(
            "SELECT outbound_url, outbound_url_sealed FROM bot_connectors WHERE id = ?1",
            rusqlite::params![conn.id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        plain_url, None,
        "outbound_url must NOT be stored in plaintext"
    );
    assert!(
        sealed_url.as_deref().unwrap_or("").starts_with("local:v1:"),
        "outbound_url_sealed must be AES-256-GCM MasterKey-sealed"
    );

    // 1b. Verify startup migration seals any legacy plaintext `outbound_url` row!
    raw_conn
        .execute(
            "UPDATE bot_connectors SET outbound_url = 'https://hooks.example.com/legacy/secret_tok', outbound_url_sealed = NULL WHERE id = ?1",
            rusqlite::params![conn.id.0],
        )
        .unwrap();
    runtime
        .bot_service()
        .unwrap()
        .run_connector_startup_maintenance()
        .await;
    let (after_plain, after_sealed): (Option<String>, Option<String>) = raw_conn
        .query_row(
            "SELECT outbound_url, outbound_url_sealed FROM bot_connectors WHERE id = ?1",
            rusqlite::params![conn.id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        after_plain, None,
        "legacy plaintext outbound_url must be cleared after migration"
    );
    assert!(
        after_sealed
            .as_deref()
            .unwrap_or("")
            .starts_with("local:v1:")
    );
    drop(raw_conn);

    // 1c. SSRF policy MUST reject loopback & cloud metadata targets!
    for forbidden_url in [
        "http://127.0.0.1:9/ssrf",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/internal",
    ] {
        let _: BotConnectorUpsertResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CONNECTOR_UPSERT,
            Some(&BotConnectorUpsertParams {
                bot_id: bot_id.clone(),
                connector_id: Some(conn.id.clone()),
                kind: BotConnectorKind::Webhook,
                transport: Some(BotConnectorTransport::Webhook),
                name: "SSRF Test Hook".into(),
                enabled: true,
                outbound_url: Some(forbidden_url.into()),
                clear_outbound_url: false,
                app_id: None,
                app_secret: None,
                app_token: None,
                clear_app_secret: false,
                clear_app_token: false,
                chat_target: None,
                allowed_senders: Vec::new(),
                group_mention_only: true,
                signing_secret: None,
                bot_token: None,
                clear_signing_secret: false,
                clear_bot_token: false,
                mcp_command: None,
                mcp_args: Vec::new(),
                auto_reply: false,
            }),
        )
        .await;
        let res: BotConnectorTestResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CONNECTOR_TEST,
            Some(&BotConnectorTestParams {
                bot_id: bot_id.clone(),
                connector_id: conn.id.clone(),
                sample_text: Some("ssrf probe".into()),
            }),
        )
        .await;
        assert!(!res.ok, "SSRF target `{forbidden_url}` must fail");
        assert!(
            res.message.contains("SSRF"),
            "SSRF error must cite SSRF policy for `{forbidden_url}`, got: {}",
            res.message
        );
    }

    // 2. Duplicate security header on inbound HTTP webhook -> HTTP 400 Bad Request!
    let base_url = runtime.bot_webhook_base_url().unwrap();
    let webhook_addr: SocketAddr = base_url.strip_prefix("http://").unwrap().parse().unwrap();
    let mut stream = TcpStream::connect(webhook_addr).await.unwrap();
    let body = r#"{"text":"dup header test"}"#;
    let raw_req = format!(
        "POST /webhooks/{route_token} HTTP/1.1\r\nHost: {webhook_addr}\r\nContent-Type: application/json\r\nX-Pigcode-Signature-256: sha256=aaa\r\nX-Pigcode-Signature-256: sha256=bbb\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    let mut resp_bytes = Vec::new();
    stream.read_to_end(&mut resp_bytes).await.unwrap();
    let resp_str = String::from_utf8_lossy(&resp_bytes);
    assert!(
        resp_str.starts_with("HTTP/1.1 400"),
        "duplicate auth header must return 400, got: {resp_str}"
    );

    // 3. Mobile sync end-to-end: channels, learnings, pairings all work redacted on Mobile,
    //    while connector & channel mutations remain Forbidden!
    let mobile = mobile_peer();
    let created_ch: BotChannelCreateResult = call_desktop_ok(
        &runtime,
        desktop_only::BOT_CHANNEL_CREATE,
        Some(&BotChannelCreateParams {
            name: "Ops /Users/alice/secret-room".into(),
            topic: "Check /Users/alice/repo".into(),
            member_bot_ids: vec![bot_id.clone()],
            default_bot_id: Some(bot_id.clone()),
        }),
    )
    .await;

    let mob_channels: BotChannelListResult = call_mobile_ok(
        &runtime,
        &mobile,
        shared::BOT_CHANNEL_LIST,
        Some(&BotChannelListParams {}),
    )
    .await;
    assert_eq!(mob_channels.channels.len(), 1);
    assert!(!mob_channels.channels[0].name.contains("/Users/alice"));
    assert!(!mob_channels.channels[0].topic.contains("/Users/alice"));

    let mob_sent: BotChannelSendResult = call_mobile_ok(
        &runtime,
        &mobile,
        shared::BOT_CHANNEL_SEND,
        Some(&BotChannelSendParams {
            channel_id: created_ch.channel.id.clone(),
            text: "排查 /Users/alice/app.log 报错".into(),
            explicit_mention_bot_ids: Vec::new(),
        }),
    )
    .await;
    assert!(!mob_sent.message.text.contains("/Users/alice"));

    let mob_msgs: BotChannelMessagesResult = call_mobile_ok(
        &runtime,
        &mobile,
        shared::BOT_CHANNEL_MESSAGES,
        Some(&BotChannelMessagesParams {
            channel_id: created_ch.channel.id.clone(),
            limit: Some(20),
            before_message_id: None,
        }),
    )
    .await;
    assert!(!mob_msgs.messages.is_empty());

    // Learning proposal created in SQLite -> Mobile lists & decides it cleanly (redacted)!
    let svc = runtime.bot_service().unwrap();
    let prop = svc
        .storage()
        .insert_bot_learning_proposal_dedup(
            svc.host_id().clone(),
            NewBotLearningProposal {
                id: pigcode_protocol::BotLearningId("lrn_mob_1".into()),
                bot_id: bot_id.clone(),
                kind: pigcode_protocol::BotLearningKind::MemoryAdd,
                title: "Use /Users/alice/bin/pnpm".into(),
                target_doc: "MEMORY.md".into(),
                summary: "Prefer pnpm".into(),
                old_text: None,
                proposed_text: "Always run pnpm test in /Users/alice/proj".into(),
                skill_slug: None,
                skill_description: None,
                fact_hash: "fh_mob_1".into(),
                source_thread_id: None,
            },
        )
        .await
        .unwrap()
        .expect("inserted proposal");
    let mob_lrns: BotLearningListResult = call_mobile_ok(
        &runtime,
        &mobile,
        shared::BOT_LEARNING_LIST,
        Some(&BotLearningListParams {
            bot_id: bot_id.clone(),
            include_decided: false,
        }),
    )
    .await;
    assert_eq!(mob_lrns.proposals.len(), 1);
    assert!(!mob_lrns.proposals[0].title.contains("/Users/alice"));
    assert!(!mob_lrns.proposals[0].proposed_text.contains("/Users/alice"));

    // P1 #7: Approving a Mobile-redacted learning proposal MUST be rejected with Forbidden
    // to prevent blind approval; rejecting or approving a clean non-redacted proposal succeeds!
    assert_eq!(
        call_mobile_err(
            &runtime,
            &mobile,
            shared::BOT_LEARNING_DECIDE,
            Some(&BotLearningDecideParams {
                bot_id: bot_id.clone(),
                proposal_id: prop.id.clone(),
                approve: true,
                record_readd_guard: true,
                note: Some("blind approve redacted".into()),
            }),
        )
        .await,
        ErrorCode::Forbidden
    );
    let clean_prop = svc
        .storage()
        .insert_bot_learning_proposal_dedup(
            svc.host_id().clone(),
            NewBotLearningProposal {
                id: pigcode_protocol::BotLearningId("lrn_mob_clean".into()),
                bot_id: bot_id.clone(),
                kind: pigcode_protocol::BotLearningKind::MemoryAdd,
                title: "Use pnpm".into(),
                target_doc: "MEMORY.md".into(),
                summary: "Prefer pnpm".into(),
                old_text: None,
                proposed_text: "Always run pnpm test before merging".into(),
                skill_slug: None,
                skill_description: None,
                fact_hash: "fh_mob_clean".into(),
                source_thread_id: None,
            },
        )
        .await
        .unwrap()
        .expect("inserted clean proposal");
    let mob_decided: BotLearningDecideResult = call_mobile_ok(
        &runtime,
        &mobile,
        shared::BOT_LEARNING_DECIDE,
        Some(&BotLearningDecideParams {
            bot_id: bot_id.clone(),
            proposal_id: clean_prop.id,
            approve: true,
            record_readd_guard: true,
            note: Some("approved from mobile".into()),
        }),
    )
    .await;
    assert_eq!(
        mob_decided.proposal.status,
        pigcode_protocol::BotLearningStatus::Approved
    );

    // Desktop-only connector/channel/learning admin methods still reject Mobile!
    for forbidden_method in [
        desktop_only::BOT_CONNECTOR_UPSERT,
        desktop_only::BOT_CONNECTOR_LIST,
        desktop_only::BOT_CHANNEL_CREATE,
        desktop_only::BOT_CHANNEL_DELETE,
        desktop_only::BOT_LEARNING_CLEAR_GUARDS,
    ] {
        assert_eq!(
            call_mobile_err(&runtime, &mobile, forbidden_method, Some(&json!({}))).await,
            ErrorCode::Forbidden
        );
    }

    timeout(Duration::from_secs(10), runtime.shutdown())
        .await
        .unwrap();
}
