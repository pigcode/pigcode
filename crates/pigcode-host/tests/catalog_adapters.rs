//! End-to-end contract tests at the adapter boundary, without vendor accounts.
use pigcode_host::agents::{
    AgentAdapter, AgentError, AgentEvent, AgentInteractionHandler, AgentLaunchConfig,
    ApprovalRequest, ApprovalResolution, BoxFuture, CancelSignal, CreateSessionRequest,
    ExecutionPolicySnapshot, QuestionRequest, QuestionResolution, RunEventSink, SendTurnRequest,
    opencode::OpenCodeAdapter,
};
use pigcode_protocol::{DeltaKind, PermissionMode, RunId, ThreadId};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Recorder(Mutex<Vec<AgentEvent>>);
impl RunEventSink for Recorder {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(event);
            Ok(())
        })
    }
}
struct Deny;
impl AgentInteractionHandler for Deny {
    fn request_approval<'a>(
        &'a self,
        _: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async { Ok(ApprovalResolution::denied("test declined")) })
    }
    fn request_question<'a>(
        &'a self,
        _: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async { Ok(QuestionResolution::cancelled("unexpected question")) })
    }
}
fn session(config: AgentLaunchConfig, cwd: &Path) -> CreateSessionRequest {
    CreateSessionRequest {
        host_session_id: "test_host_session".into(),
        thread_id: ThreadId("thread_test".into()),
        cwd: cwd.to_owned(),
        resume_native_session_id: None,
        fork_session: false,
        policy: ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false)
            .with_model(Some("qa/demo".into())),
        launch_config: config,
        mcp_endpoint: None,
        compiled_mcp: Vec::new(),
        claude_settings_json: None,
        capabilities_fingerprint: String::new(),
    }
}
fn turn(input: &CreateSessionRequest, id: String, cancel: CancelSignal) -> SendTurnRequest {
    SendTurnRequest {
        session_id: id,
        host_session_id: input.host_session_id.clone(),
        native_session_id: None,
        thread_id: input.thread_id.clone(),
        run_id: RunId("run_test".into()),
        cwd: input.cwd.clone(),
        prompt: "ping".into(),
        attachments: Vec::new(),
        skill_refs: Vec::new(),
        policy: input.policy.clone(),
        mcp_endpoint: None,
        compiled_mcp: Vec::new(),
        claude_settings_json: None,
        capabilities_fingerprint: String::new(),
        cancel,
        interactions: Arc::new(Deny),
    }
}

async fn open_code_mock(
    v2: bool,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    Arc<Mutex<Vec<(String, Value)>>>,
) {
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::{Request, Response, body::Incoming, service::service_fn};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/prefix", listener.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let history = calls.clone();
    let server = tokio::spawn(async move {
        while let Ok((io, _)) = listener.accept().await {
            let log = history.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let log = log.clone();
                    async move {
                        let mut status = 200;
                        let mut mime = "application/json";
                        let path = req.uri().path().to_owned();
                        let method = req.method().clone();
                        let authorized = req
                            .headers()
                            .get("authorization")
                            .is_some_and(|v| v == "Basic b3BlbmNvZGU6dGVzdA==");
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let data: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        let blocked = data["text"] == "hold";
                        log.lock().unwrap().push((format!("{method} {path}"), data));
                        if blocked {
                            tokio::time::sleep(Duration::from_secs(15)).await;
                        }
                        let reply = if !authorized {
                            status = 401;
                            "do not expose the server response".to_owned()
                        } else {
                            match path.strip_prefix("/prefix").unwrap_or("") {
                                "/api/info" if v2=>json!({"version":"2.5.1"}).to_string(),
                                "/api/model" if log.lock().unwrap().iter().filter(|(request,_)|request.ends_with("/api/model")).count()==1 => {
                                    status=503;String::new()
                                }
                                "/api/model" if v2=>json!({"data":[{"id":"demo","name":"Demo","providerID":"qa","limit":{"context":8192},"enabled":true},{"id":"hidden","providerID":"qa","enabled":false}]}).to_string(),
                                "/api/session" if v2=>json!({"data":{"id":"ses_demo"}}).to_string(),
                                "/api/session/ses_demo/prompt"=>json!({"data":{"id":"msg_q"}}).to_string(),
                                "/api/event" if v2=>{
                                    mime="text/event-stream";
                                    let mut events=String::new();
                                    for (kind,mut details) in [
                                        ("session.text.delta",json!({"sessionID":"ses_other","delta":"wrong"})),
                                        ("session.execution.started",json!({})),
                                        ("session.text.delta",json!({"delta":"Po"})),
                                        ("session.text.delta",json!({"delta":"ng"})),
                                        ("session.text.ended",json!({"text":"Pong"})),
                                        ("permission.asked",json!({"id":"per_check","action":"edit","resources":["demo.txt"]})),
                                        ("session.step.ended",json!({"tokens":{"input":2,"output":1}})),
                                        ("session.step.ended",json!({"tokens":{"input":3,"output":2}})),
                                        ("session.usage.updated",json!({"tokens":{"input":24,"output":35}})),
                                        ("session.execution.succeeded",json!({})),
                                    ]{
                                        if details.get("sessionID").is_none(){details["sessionID"]=json!("ses_demo");}
                                        events.push_str(&format!("data: {}\r\n\r\n",json!({"type":kind,"data":details})));
                                    }
                                    events
                                }
                                "/api/session/ses_demo/interrupt"|"/api/session/ses_demo/permission/per_check/reply"|"/api/session/ses_demo" =>"{}".to_owned(),
                                _=>{status=404;"{}".to_owned()}
                            }
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(status)
                                .header("content-type", mime)
                                .body(Full::new(Bytes::from(reply)))
                                .unwrap(),
                        )
                    }
                });
                let _result = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(io), service)
                    .await;
            });
        }
    });
    (url, server, calls)
}

#[tokio::test]
async fn opencode_2_external_server_scopes_events_models_credentials_and_permissions() {
    let (url, task, calls) = open_code_mock(true).await;
    let adapter = OpenCodeAdapter::default();
    let mut config = AgentLaunchConfig {
        instance_id: Some("opencode_work".into()),
        extra: json!({"serverUrl":url}),
        ..Default::default()
    };
    let unauthorized = adapter.detect(&config).await.unwrap();
    assert!(!unauthorized.available);
    assert!(!format!("{unauthorized:?}").contains("do not expose"));
    config
        .env
        .insert("OPENCODE_SERVER_PASSWORD".into(), "test".into());
    assert_eq!(
        adapter.detect(&config).await.unwrap().version.as_deref(),
        Some("2.5.1")
    );
    let models = adapter.list_models(&config).await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "qa/demo");
    assert_eq!(models[0].context_window, Some(8192));
    let dir = tempfile::tempdir().unwrap();
    let req = session(config, dir.path());
    let handle = adapter.create_session(req.clone()).await.unwrap();
    assert_eq!(handle.native_session_id.as_deref(), Some("ses_demo"));
    let (_ctl, signal) = CancelSignal::channel();
    let sink = Arc::new(Recorder::default());
    let result = tokio::time::timeout(
        Duration::from_secs(6),
        adapter.send(turn(&req, handle.session_id.clone(), signal), sink.clone()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result.final_text.as_deref(), Some("Pong"));
    assert_eq!(result.usage.unwrap().output_tokens, 3);
    let text: String = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Delta {
                kind: DeltaKind::Text,
                delta,
                ..
            } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Pong");
    adapter.dispose(&handle.session_id).await.unwrap();
    let calls = calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .any(|(p, b)| p.ends_with("permission/per_check/reply") && b["decision"] == "reject")
    );
    assert!(!calls.iter().any(|(p, _)| p.contains("shutdown")));
    task.abort();
}

#[tokio::test]
async fn host_keeps_opencode_service_separate_from_legacy_and_projects_password_out() {
    use pigcode_host::{HostRuntime, HostStartOptions, config::HostConfig};
    use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = tmp.path().to_owned();
    let mut options = HostStartOptions::new(cfg);
    options.lan_config_override = Some(None);
    options.disable_ambient_cli_discovery = true;
    let mut host = HostRuntime::start_with_options(options).await.unwrap();
    let rpc = host.desktop_rpc().unwrap();
    let dispatch = |method: &str, p: Value| {
        rpc.dispatch_local(RpcRequest::new(
            uuid::Uuid::new_v4().to_string(),
            method.to_owned(),
            Some(p),
        ))
    };
    let success = |r: RpcMessage| match r {
        RpcMessage::Success(r) => r.result,
        _ => panic!("unexpected response: {r:?}"),
    };
    let initial = success(dispatch("agent.list", json!({})).await);
    assert_eq!(initial["instances"].as_array().unwrap().len(), 2);
    let catalog = success(dispatch("agent.catalog", json!({})).await);
    assert!(
        catalog["drivers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["driverKind"] == "opencode")
    );
    let (url, task, _) = open_code_mock(true).await;
    let mut create = json!({
        "driverKind":"opencode","instanceId":"opencode","source":{"kind":"builtin"},"commandId":"opencode-test",
        "config":{"serverUrl":"https://user:private@invalid.example","secretEnv":{"OPENCODE_SERVER_PASSWORD":"test"}}
    });
    assert!(
        matches!(dispatch("agent.create",create.clone()).await,RpcMessage::Failure(fail)if fail.error.code==ErrorCode::InvalidParams)
    );
    create["config"]["serverUrl"] = json!(url);
    success(dispatch("agent.create", create.clone()).await);
    let status = success(dispatch("agent.probe", json!({"instanceId":"opencode"})).await);
    assert_eq!(status["probe"]["ok"], true, "{status}");
    let list = success(dispatch("agent.list", json!({})).await);
    let item = list["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "opencode")
        .unwrap();
    assert_eq!(item["agentId"], "opencode");
    assert_eq!(item["origin"], "builtin-default");
    assert_eq!(item["configSummary"]["serverUrl"], url);
    assert_eq!(item["models"][0]["id"], "qa/demo");
    assert!(
        item["configSummary"]["env"]
            .get("OPENCODE_SERVER_PASSWORD")
            .is_none()
    );
    assert!(
        matches!(dispatch("agent.delete",json!({"instanceId":"opencode","removeRegistryFiles":false})).await,RpcMessage::Failure(fail) if fail.error.code==ErrorCode::InvalidParams)
    );
    // Repro from desktop: stop the first service, add another instance
    // sharing its endpoint, probe the second and reset the first.
    success(
        dispatch(
            "agent.configure",
            json!({
                "agentId":"opencode","instanceId":"opencode","config":{"enabled":false}
            }),
        )
        .await,
    );
    create["instanceId"] = json!("opencode_2");
    create["commandId"] = json!("opencode-another");
    success(dispatch("agent.create", create.clone()).await);
    let probe = success(dispatch("agent.probe", json!({"instanceId":"opencode_2"})).await);
    assert_eq!(probe["probe"]["ok"], true);
    let ack = success(
        dispatch(
            "agent.reset",
            json!({"instanceId":"opencode","commandId":"reset-open"}),
        )
        .await,
    );
    assert_eq!(ack["visible"], false);
    let check_models = |reply: &Value| {
        let sibling = reply["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "opencode_2")
            .unwrap();
        assert_eq!(
            sibling["models"][0]["id"], "qa/demo",
            "unrelated change dropped the second service's inventory"
        );
    };
    check_models(&success(dispatch("agent.list", json!({})).await));
    for patch in [
        json!({"displayName":"工作"}),
        json!({"accentColor":"#7C3AED"}),
        json!({"enabled":false}),
        json!({"enabled":true}),
    ] {
        let disabled = patch.get("enabled") == Some(&Value::Bool(false));
        success(
            dispatch(
                "agent.configure",
                json!({"agentId":"opencode","instanceId":"opencode_2","config":patch}),
            )
            .await,
        );
        if !disabled {
            check_models(&success(dispatch("thread.draftOptions", json!({})).await));
        }
    }
    create["instanceId"] = json!("opencode_3");
    create["commandId"] = json!("opencode-third");
    success(dispatch("agent.create", create).await);
    success(dispatch("agent.delete", json!({"instanceId":"opencode_3"})).await);
    check_models(&success(dispatch("agent.list", json!({})).await));
    host.shutdown().await;
    drop(host);
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = tmp.path().to_owned();
    let mut options = HostStartOptions::new(cfg);
    options.lan_config_override = Some(None);
    options.disable_ambient_cli_discovery = true;
    let mut host = HostRuntime::start_with_options(options).await.unwrap();
    let rpc = host.desktop_rpc().unwrap();
    let dispatch = |method: &str, p: Value| {
        rpc.dispatch_local(RpcRequest::new(
            uuid::Uuid::new_v4().to_string(),
            method.to_owned(),
            Some(p),
        ))
    };
    check_models(&success(dispatch("agent.list", json!({})).await));
    let cache = tmp.path().join("cache/agent-models");
    let snapshots: Vec<_> = std::fs::read_dir(&cache).unwrap().collect();
    assert_eq!(snapshots.len(), 1);
    let content = std::fs::read_to_string(snapshots[0].as_ref().unwrap().path()).unwrap();
    assert!(content.starts_with("local:v1:") && !content.contains("qa/demo"));
    success(
        dispatch(
            "agent.configure",
            json!({"agentId":"opencode","instanceId":"opencode_2","config":{
                "secretEnv":{"OPENCODE_SERVER_PASSWORD":"changed"}
            }}),
        )
        .await,
    );
    assert!(
        std::fs::read_dir(cache).unwrap().next().is_none(),
        "rotating the secret must retire the old model catalog"
    );
    success(dispatch("agent.delete", json!({"instanceId":"opencode_2"})).await);
    assert_eq!(
        success(dispatch("agent.list", json!({})).await)["instances"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    host.shutdown().await;
    task.abort();
}

// This opt-in integration uses a private HOME and a local fake OpenAI-compatible
// endpoint only. It never requires credentials or the developer's OpenCode DB.
#[tokio::test]
#[ignore = "set PIGCODE_TEST_OPENCODE_BIN to an OpenCode 2 executable"]
async fn real_opencode_v2_runs_a_streamed_turn_and_resumes_in_a_private_home() {
    exercise_cli("PIGCODE_TEST_OPENCODE_BIN", true).await;
}

#[tokio::test]
#[ignore = "set PIGCODE_TEST_OPENCODE_V1_BIN to an OpenCode 1 executable"]
async fn real_opencode_v1_uses_the_legacy_service_protocol_in_a_private_home() {
    exercise_cli("PIGCODE_TEST_OPENCODE_V1_BIN", false).await;
}

async fn exercise_cli(var: &str, v2: bool) {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("workspace");
    std::fs::create_dir(&cwd).unwrap();
    let (port, server) = test_model_endpoint().await;
    let settings = json!({"providers":{"qa":{"name":"QA","package":"@ai-sdk/openai-compatible",
        "settings":{"apiKey":"placeholder","baseURL":format!("http://127.0.0.1:{port}/v1")},
        "models":{"demo":{"name":"Mock Model","limit":{"context":16000,"output":2400}}}}}});
    let settings = if v2 {
        settings
    } else {
        json!({"enabled_providers":["qa"],"share":"disabled","provider":{"qa":{"name":"QA","npm":"@ai-sdk/openai-compatible","options":{"baseURL":format!("http://127.0.0.1:{port}/v1"),"apiKey":"placeholder"},"models":{"demo":{"name":"Mock Model","limit":{"context":16000,"output":2400}}}}}})
    };
    std::fs::write(cwd.join("opencode.json"), settings.to_string()).unwrap();
    let mut launch = AgentLaunchConfig {
        instance_id: Some("opencode_qa".into()),
        profile_dir: Some(cwd.clone()),
        binary_path: Some(std::env::var_os(var).unwrap().into()),
        ..Default::default()
    };
    for key in [
        "HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
    ] {
        let dir = root.path().join(key);
        std::fs::create_dir_all(&dir).unwrap();
        launch
            .env
            .insert(key.into(), dir.to_string_lossy().into_owned());
    }
    launch
        .env
        .insert("OPENCODE_DISABLE_MODELS_FETCH".into(), "true".into());
    launch
        .env
        .insert("OPENCODE_DISABLE_DEFAULT_PLUGINS".into(), "true".into());
    launch.env.insert("DO_NOT_TRACK".into(), "1".into());
    launch.env_remove = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|s| !matches!(s.as_str(), "PATH" | "TMPDIR" | "SystemRoot" | "SYSTEMROOT"))
        .collect();
    let adapter = OpenCodeAdapter::default();
    verify_two_turns(&adapter, launch, &cwd).await;
    server.abort();
}

#[tokio::test]
async fn cancelling_an_opencode_turn_interrupts_only_the_matching_run() {
    let (url, task, calls) = open_code_mock(true).await;
    let adapter = OpenCodeAdapter::default();
    let mut cfg = AgentLaunchConfig {
        extra: json!({"serverUrl":url}),
        ..Default::default()
    };
    cfg.env
        .insert("OPENCODE_SERVER_PASSWORD".into(), "test".into());
    let dir = tempfile::tempdir().unwrap();
    let req = session(cfg, dir.path());
    let id = adapter
        .create_session(req.clone())
        .await
        .unwrap()
        .session_id;
    let (_c, signal) = CancelSignal::channel();
    let mut blocked = turn(&req, id.clone(), signal);
    blocked.prompt = "hold".into();
    let sender = adapter.send(blocked, Arc::new(Recorder::default()));
    let interrupt = async {
        while !calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, p)| p["text"] == "hold")
        {
            tokio::task::yield_now().await;
        }
        adapter
            .interrupt(&id, &RunId("another_run".into()))
            .await
            .unwrap();
        tokio::task::yield_now().await;
        assert!(
            !calls
                .lock()
                .unwrap()
                .iter()
                .any(|(path, _)| path.ends_with("/interrupt"))
        );
        adapter
            .interrupt(&id, &RunId("run_test".into()))
            .await
            .unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(sender, interrupt)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(AgentError::Interrupted { .. })));
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.ends_with("/interrupt"))
            .count(),
        1
    );
    adapter.dispose(&id).await.unwrap();
    task.abort();
}

async fn test_model_endpoint() -> (u16, tokio::task::JoinHandle<()>) {
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::{Request, Response, body::Incoming, service::service_fn};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((io, _)) = listener.accept().await {
            tokio::spawn(async move {
                let handler = service_fn(|req: Request<Incoming>| async move {
                    let raw = req.into_body().collect().await.unwrap().to_bytes();
                    let prompt: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                    let messages = prompt["messages"].as_array().cloned().unwrap_or_default();
                    let ask_write = messages.iter().any(|m| {
                        m["role"] == "user" && m["content"].to_string().contains("qa-deny-write")
                    }) && !messages.iter().any(|m| m["role"] == "tool");
                    let mut data = String::new();
                    for piece in if ask_write {
                        vec!["call", ""]
                    } else {
                        vec!["Pigcode ", "QA reply", ""]
                    } {
                        let delta = if ask_write {
                            if piece.is_empty() {
                                json!({})
                            } else {
                                let args=json!({"path":"must-not-be-created.txt","content":"test denied"}).to_string();
                                json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_QA","type":"function","function":{"name":"write","arguments":args}}]})
                            }
                        } else {
                            json!({"role":"assistant","content":piece})
                        };
                        let finish = if piece.is_empty() {
                            Some(if ask_write { "tool_calls" } else { "stop" })
                        } else {
                            None
                        };
                        let response = json!({"id":"qa","object":"chat.completion.chunk","created":100,"model":"demo","choices":[{"index":0,"delta":delta,"finish_reason":finish}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}});
                        data.push_str(&format!("data: {response}\n\n"));
                    }
                    data.push_str("data: [DONE]\n\n");
                    Ok::<_, std::convert::Infallible>(
                        Response::builder()
                            .header("content-type", "text/event-stream")
                            .body(Full::new(Bytes::from(data)))
                            .unwrap(),
                    )
                });
                let _result = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(io), handler)
                    .await;
            });
        }
    });
    (port, server)
}
async fn verify_two_turns(adapter: &dyn AgentAdapter, launch: AgentLaunchConfig, cwd: &Path) {
    let models = adapter.list_models(&launch).await.unwrap();
    assert!(
        models.iter().any(|m| m.id == "qa/demo"),
        "mock model missing among {} entries",
        models.len()
    );
    let mut req = session(launch, cwd);
    for _ in 0..2 {
        let handle = adapter.create_session(req.clone()).await.unwrap();
        if req.resume_native_session_id.is_some() {
            assert_eq!(req.resume_native_session_id, handle.native_session_id)
        }
        let (_controller, cancel) = CancelSignal::channel();
        let sink = Arc::new(Recorder::default());
        let result = tokio::time::timeout(
            Duration::from_secs(35),
            adapter.send(turn(&req, handle.session_id.clone(), cancel), sink),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.final_text.as_deref(), Some("Pigcode QA reply"));
        assert_eq!(result.usage.unwrap().output_tokens, 2);
        req.resume_native_session_id = handle.native_session_id;
        adapter.dispose(&handle.session_id).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "set PIGCODE_TEST_PI_BIN to a Pi 0.84.3+ executable"]
async fn real_pi_rpc_loads_available_models_streams_and_reopens_the_same_session() {
    use pigcode_host::agents::pi::PiAdapter;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("workspace");
    std::fs::create_dir(&cwd).unwrap();
    let home = root.path().join("home");
    let pi = home.join("pi");
    std::fs::create_dir_all(&pi).unwrap();
    let (port, server) = test_model_endpoint().await;
    let config = json!({"providers":{"qa":{"baseUrl":format!("http://127.0.0.1:{port}/v1"),"api":"openai-completions",
        "apiKey":"placeholder","models":[{"id":"demo","name":"Mock Model","contextWindow":16000,"maxTokens":2400}]}}});
    std::fs::write(pi.join("models.json"), config.to_string()).unwrap();
    let mut launch = AgentLaunchConfig {
        instance_id: Some("pi_work".into()),
        profile_dir: Some(root.path().to_owned()),
        binary_path: Some(std::env::var_os("PIGCODE_TEST_PI_BIN").unwrap().into()),
        ..Default::default()
    };
    launch
        .env
        .insert("HOME".into(), home.to_string_lossy().into());
    launch
        .env
        .insert("PI_CODING_AGENT_DIR".into(), pi.to_string_lossy().into());
    launch
        .env
        .insert("PI_SKIP_VERSION_CHECK".into(), "1".into());
    launch.env.insert("PI_OFFLINE".into(), "1".into());
    launch.env_remove = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|s| !matches!(s.as_str(), "PATH" | "TMPDIR" | "SystemRoot" | "SYSTEMROOT"))
        .collect();
    let adapter = PiAdapter::default();
    assert!(adapter.detect(&launch).await.unwrap().available);
    verify_two_turns(&adapter, launch.clone(), &cwd).await;
    let request = session(launch, &cwd);
    let handle = adapter.create_session(request.clone()).await.unwrap();
    let (_c, signal) = CancelSignal::channel();
    let mut req = turn(&request, handle.session_id.clone(), signal);
    req.prompt = "qa-deny-write".into();
    let counter = Arc::new(DenyTool::default());
    req.interactions = counter.clone();
    let sink = Arc::new(Recorder::default());
    let result = tokio::time::timeout(Duration::from_secs(15), adapter.send(req, sink))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.final_text.as_deref(), Some("Pigcode QA reply"));
    assert_eq!(counter.0.lock().unwrap().as_slice(), ["write"]);
    assert!(!cwd.join("must-not-be-created.txt").exists());
    adapter.dispose(&handle.session_id).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn pi_rejects_launch_parameters_that_take_over_session_or_transport() {
    use pigcode_host::agents::pi::PiAdapter;
    let adapter = PiAdapter::default();
    let cwd = tempfile::tempdir().unwrap();
    for args in [
        vec!["--session", "a.jsonl"],
        vec!["--mode=text"],
        vec!["--provider", "example"],
        vec!["-c"],
        vec!["--tools", "bash"],
    ] {
        let cfg = AgentLaunchConfig {
            launch_args: args.into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        assert!(matches!(
            adapter.create_session(session(cfg, cwd.path())).await,
            Err(AgentError::InvalidConfig { .. })
        ));
    }
}

#[derive(Default)]
struct DenyTool(Mutex<Vec<String>>);
impl AgentInteractionHandler for DenyTool {
    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        self.0.lock().unwrap().push(request.payload.tool_name);
        Box::pin(async { Ok(ApprovalResolution::denied("declined")) })
    }
    fn request_question<'a>(
        &'a self,
        _: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async { Ok(QuestionResolution::cancelled("declined")) })
    }
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "set PIGCODE_TEST_MUSE_BIN to an official Muse Code CLI with the echo provider"]
async fn real_muse_msp_streams_and_resumes_offline_with_echo_provider() {
    use pigcode_host::agents::muse::MuseAdapter;
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let cwd = root.path().join("workspace");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(&home).unwrap();
    let script = root.path().join("muse-offline");
    std::fs::write(
        &script,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then exec "$MUSE_TEST_BINARY" "$@"; fi
exec "$MUSE_TEST_BINARY" "$@" --provider echo
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = AgentLaunchConfig {
        instance_id: Some("muse_work".into()),
        binary_path: Some(script),
        profile_dir: Some(root.path().into()),
        ..Default::default()
    };
    config.env_remove = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|s| !matches!(s.as_str(), "PATH" | "TMPDIR" | "SystemRoot" | "SYSTEMROOT"))
        .collect();
    config.env.insert(
        "MUSE_TEST_BINARY".into(),
        std::env::var("PIGCODE_TEST_MUSE_BIN").unwrap(),
    );
    config
        .env
        .insert("HOME".into(), home.to_string_lossy().into_owned());
    config.env.insert(
        "MUSE_HOME".into(),
        home.join("muse").to_string_lossy().into_owned(),
    );
    config.env.insert("DO_NOT_TRACK".into(), "1".into());
    let adapter = MuseAdapter::default();
    let status = adapter.detect(&config).await.unwrap();
    assert!(status.available);
    let _models = adapter.list_models(&config).await.unwrap();
    let mut req = session(config, &cwd);
    req.policy.model_id = None;
    for index in 0..2 {
        let handle = adapter.create_session(req.clone()).await.unwrap();
        if index == 1 {
            assert_eq!(handle.native_session_id, req.resume_native_session_id);
        }
        assert!(handle.native_session_id.is_some());
        let (_cancel, signal) = CancelSignal::channel();
        let mut call = turn(&req, handle.session_id.clone(), signal);
        call.prompt = format!("hello{index}");
        let sink = Arc::new(Recorder::default());
        let reply = tokio::time::timeout(Duration::from_secs(12), adapter.send(call, sink.clone()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.final_text, Some(format!("echo: hello{index}")));
        assert!(sink.0.lock().unwrap().iter().any(|event|matches!(event,AgentEvent::Delta{kind:DeltaKind::Text,delta,..}if delta.contains("hello"))));
        req.resume_native_session_id = handle.native_session_id;
        adapter.dispose(&handle.session_id).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "set PIGCODE_TEST_GROK_ROOT to a private npm prefix with @cursor/sdk installed"]
async fn grok_loads_vendor_sdk_in_an_isolated_signed_out_home_without_sending_prompts() {
    use pigcode_host::agents::grok::GrokBuildAdapter;
    let root = tempfile::tempdir().unwrap();
    let mut config = AgentLaunchConfig {
        instance_id: Some("cursor".into()),
        profile_dir: Some(root.path().to_owned()),
        ..Default::default()
    };
    config.env.insert(
        "PIGCODE_GROK_SDK_DIR".into(),
        std::env::var("PIGCODE_TEST_GROK_ROOT").unwrap(),
    );
    let adapter = GrokBuildAdapter::default();
    let info = adapter.detect(&config).await.unwrap();
    assert!(info.available, "{info:?}");
    assert_eq!(info.auth.as_ref().map(|a| a.logged_in), Some(false));
    assert!(matches!(
        adapter.list_models(&config).await,
        Err(AgentError::AuthRequired { .. })
    ));
}

#[tokio::test]
#[ignore = "requires Node.js 22.13 or newer, SDK boundary is a local test fixture"]
async fn grok_worker_delivers_streamed_messages_and_preserves_the_native_id() {
    use pigcode_host::agents::grok::GrokBuildAdapter;
    let root = tempfile::tempdir().unwrap();
    let sdk = root
        .path()
        .join("tools/grok-build/node_modules/@cursor/sdk");
    std::fs::create_dir_all(&sdk).unwrap();
    std::fs::write(
        sdk.join("package.json"),
        r#"{"name":"@cursor/sdk","version":"1.5.5","main":"index.js","exports":"./index.js"}"#,
    )
    .unwrap();
    std::fs::write(sdk.join("index.js"),r#"
function local(id, options){
  if (!options.local.cwd || !options.local.sandboxOptions.enabled || !options.local.autoReview || options.apiKey !== 'fixture' || process.env.CURSOR_API_KEY) throw Error('wrong settings');
  return {agentId:id,close(){}, async send(prompt) {
    return {
       async *stream(){
         yield {type:"thinking",text:"thinking"};
         yield {type:"tool_call",name:"read",call_id:"t1",status:"running",args:{}};
         yield {type:"tool_call",name:"read",call_id:"t1",status:"completed",result:{}};
         yield {type:"assistant",message:{content:[{type:"text",text:"echo: "+prompt}]}};
       },
       async wait(){return {status:"finished",result:"echo: "+prompt,usage:{inputTokens:2,outputTokens:3,cacheReadTokens:5,cacheWriteTokens:7}};}
    }
  }};
}
exports.Agent={create:async opts=>local("native-fixture",opts), resume:async(id,opts)=>local(id,opts)};
exports.Cursor={auth:{status:async()=>({status:"logged-out"})},models:{list:async()=>[{id:"demo",displayName:"Demo"}]}};
"#).unwrap();
    let mut cfg = AgentLaunchConfig {
        instance_id: Some("cursor_a".into()),
        profile_dir: Some(root.path().to_owned()),
        ..Default::default()
    };
    cfg.env.insert("CURSOR_API_KEY".into(), "fixture".into());
    let adapter = GrokBuildAdapter::default();
    assert_eq!(adapter.list_models(&cfg).await.unwrap()[0].id, "demo");
    let mut req = session(cfg, root.path());
    req.policy =
        ExecutionPolicySnapshot::new(PermissionMode::Auto, false).with_model(Some("demo".into()));
    for _ in 0..2 {
        let handle = adapter.create_session(req.clone()).await.unwrap();
        assert_eq!(handle.native_session_id.as_deref(), Some("native-fixture"));
        let (_cancel, signal) = CancelSignal::channel();
        let sink = Arc::new(Recorder::default());
        let result = adapter
            .send(turn(&req, handle.session_id.clone(), signal), sink.clone())
            .await
            .unwrap();
        assert_eq!(result.final_text.as_deref(), Some("echo: ping"));
        let usage = result.usage.unwrap();
        assert_eq!(usage.output_tokens, 3);
        assert_eq!(usage.effective_context_used(), 14);
        assert!(
            sink.0
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e,AgentEvent::ToolCompleted{tool_id,..}if tool_id=="t1"))
        );
        req.resume_native_session_id = handle.native_session_id;
        adapter.dispose(&handle.session_id).await.unwrap();
    }
    req.policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);
    assert!(matches!(
        adapter.create_session(req).await,
        Err(AgentError::InvalidConfig { .. })
    ));
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "set PIGCODE_TEST_KIRO_BIN and PIGCODE_TEST_FX_BIN to test the signed-out CLI state"]
async fn real_kiro_and_fx_do_not_report_ready_without_a_login() {
    let root = tempfile::tempdir().unwrap();
    let acp = pigcode_host::agents::acp::AcpAdapter::new();
    for (var, kind, args) in [
        (
            "PIGCODE_TEST_KIRO_BIN",
            "kiro",
            vec!["acp", "--agent-engine=v3", "--auth-method=cli"],
        ),
        ("PIGCODE_TEST_FX_BIN", "fx", vec!["acp"]),
    ] {
        let dir = root.path().join(kind);
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = AgentLaunchConfig {
            instance_id: Some(kind.into()),
            profile_dir: Some(dir.clone()),
            binary_path: Some(std::env::var_os(var).unwrap().into()),
            launch_args: args.into_iter().map(str::to_owned).collect(),
            extra: json!({"driverKind":kind}),
            ..Default::default()
        };
        config.env_remove = std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|s| !matches!(s.as_str(), "PATH" | "TMPDIR"))
            .collect();
        for key in ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"] {
            let path = dir.join(key);
            std::fs::create_dir_all(&path).unwrap();
            config
                .env
                .insert(key.into(), path.to_string_lossy().into_owned());
        }
        config.env.insert("DO_NOT_TRACK".into(), "1".into());
        config
            .env
            .insert("KIRO_CLI_DISABLE_TELEMETRY".into(), "1".into());
        config.env.insert("BROWSER".into(), "/usr/bin/false".into());
        let status = acp.detect(&config).await.unwrap();
        assert!(status.available, "{kind} program should be available");
        assert_eq!(
            status.auth.as_ref().map(|a| a.logged_in),
            Some(false),
            "{kind} must report signed-out"
        );
        let models = acp.list_models(&config).await.unwrap();
        let init = pigcode_host::agents::acp::probe_acp_launch(
            &config,
            Some(dir),
            Some(Duration::from_secs(18)),
        )
        .await;
        if kind == "kiro" {
            assert!(models.is_empty());
            assert!(init.ok && init.agent_name.as_deref() == Some("Kiro CLI Agent"));
        } else {
            assert!(
                models.is_empty(),
                "a signed-out gateway must not advertise its public listing as usable"
            );
            assert!(
                !init.ok
                    && init
                        .error
                        .is_some_and(|e| e.to_ascii_lowercase().contains("login"))
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn fx_groups_signed_in_backends_without_touching_the_default_provider() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let fx = tmp.path().join("fx");
    let log = tmp.path().join("calls");
    std::fs::write(
        tmp.path().join("settings.json"),
        r#"{"providers":{"work":{},"bad:id":{}}}"#,
    )
    .unwrap();
    std::fs::write(
        &fx,
        r#"#!/bin/sh
[ -n "$FX_HOME" ] && printf '%s %s %s\n' "$1" "$FX_PROVIDER" "$FX_MODEL" >> "$FX_HOME/calls"
case "$1" in
  --version) echo 'fx 0.0.20' ;;
  status) case "$FX_PROVIDER" in
    google|work) echo '{"auth":"api-key"}' ;;
    *) echo '{"auth":"missing","model":"free"}' ;;
  esac ;;
  models) echo '{"models":[{"id":"chat","name":"Chat","efforts":["low","high"]}],"ids":["chat"]}' ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fx, std::fs::Permissions::from_mode(0o700)).unwrap();
    let acp = pigcode_host::agents::acp::AcpAdapter::new();
    let cfg = AgentLaunchConfig {
        instance_id: Some("workbench".into()),
        profile_dir: Some(tmp.path().to_owned()),
        env: [("FX_HOME".into(), tmp.path().to_string_lossy().into_owned())].into(),
        binary_path: Some(fx),
        launch_args: vec!["acp".into()],
        extra: json!({"driverKind":"fx"}),
        ..Default::default()
    };
    let (status, models) = tokio::join!(acp.detect(&cfg), acp.passive_models(&cfg));
    assert!(status.unwrap().auth.unwrap().logged_in);
    let models = models.unwrap();
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["google:chat", "work:chat"]
    );
    assert_eq!(models[0].efforts.len(), 2);
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("models google default") && log.contains("models work default"));
    assert!(!log.contains("models gateway") && !log.contains("bad:id"));
    assert!(
        !log.lines()
            .any(|l| l.starts_with("provider ") || l.starts_with("acp "))
    );
}
