//! Muse Session Protocol over a host-owned `muse serve` process.
//! No SDK or provider credentials are bundled with the Rust host.
mod stream;
use super::runtime::{self, Fingerprint, JsonLines, Sessions, fingerprint, protocol};
use super::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, ExecutionPolicySnapshot,
    ProcessTreeRegistry, RunEventSink, SendTurnRequest, TurnOutcome,
};
use pigcode_protocol::{AgentModelOption, ModelEffortOption, PermissionMode, RunId};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::timeout;
use uuid::Uuid;

type Models = HashMap<Fingerprint, (Instant, Vec<AgentModelOption>)>;

#[derive(Default)]
pub struct MuseAdapter {
    tree: Option<ProcessTreeRegistry>,
    sessions: Sessions<tokio::sync::Mutex<Msp>>,
    catalog: Mutex<Models>,
}

struct Msp {
    io: JsonLines,
    pending: VecDeque<Value>,
    id: String,
    workspace: std::path::PathBuf,
    policy: Option<ExecutionPolicySnapshot>,
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn permissions(p: &ExecutionPolicySnapshot) -> (&'static str, &'static str) {
    if !p.enforce_host_approval_hooks && !p.plan_mode {
        match p.permission_mode {
            PermissionMode::FullAccess => return ("allowAll", ":unrestricted"),
            PermissionMode::Auto => return ("promptUnmatched", ":auto-review"),
            _ => {}
        }
    }
    ("promptUnmatched", ":ask-me")
}
impl Msp {
    async fn open(
        cfg: &AgentLaunchConfig,
        cwd: &Path,
        tree: Option<&ProcessTreeRegistry>,
        policy: Option<&ExecutionPolicySnapshot>,
    ) -> Result<Self, AgentError> {
        let workspace = cwd.canonicalize().map_err(|_| AgentError::InvalidConfig {
            message: "找不到 Muse 工作目录".into(),
        })?;
        let bin = runtime::binary(cfg, "muse")?;
        let mut args = vec!["serve".into()];
        if policy.is_none() || policy.is_some_and(|p| p.plan_mode) {
            args.extend(["--disable-shell".into(), "--disable-write".into()]);
            if policy.is_none() {
                args.push("--no-session-log".into());
            }
        } else if policy.is_some_and(|p| permissions(p).0 == "allowAll") {
            args.push("--trust-workspace".into());
        }
        let mut command = runtime::command(cfg, &bin, &args);
        if !cfg.env.contains_key("META_API_KEY") {
            command.env_remove("META_API_KEY");
        }
        command.current_dir(&workspace);
        let io = JsonLines::open(command, tree, "muse", cfg.instance_id.as_deref())?;
        let mut host = Self {
            io,
            workspace,
            pending: VecDeque::new(),
            id: String::new(),
            policy: policy.cloned(),
        };
        let response=host.call("initialize",json!({"clientInfo":{"name":"pigcode","title":"Pigcode","version":env!("CARGO_PKG_VERSION")},"capabilities":{"requestedCapabilities":[]}})).await?;
        if response["schema"]["version"] != 1 || !response["schema"]["fingerprint"].is_string() {
            return Err(protocol("此 Muse Code 的 MSP 协议版本不受支持"));
        }
        host.io
            .send(&json!({"jsonrpc":"2.0","method":"initialized","params":{}}))
            .await?;
        Ok(host)
    }

    async fn read(&mut self) -> Result<Value, AgentError> {
        loop {
            let message = self.io.read().await?;
            if message["jsonrpc"] != "2.0" {
                return Err(protocol("无效的 MSP 消息"));
            }
            if message.get("method").is_some() && message.get("id").is_some() {
                // MSP requests delivery acknowledgement separately from the
                // explicit approval/decide or userInput/answer command.
                let response = if matches!(
                    text(&message, "method"),
                    "approval/request" | "userInput/request"
                ) {
                    json!({"jsonrpc":"2.0","id":message["id"],"result":{}})
                } else {
                    json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"Method not found"}})
                };
                self.io.send(&response).await?;
            } else {
                return Ok(message);
            }
        }
    }

    async fn call(&mut self, method: &str, mut args: Value) -> Result<Value, AgentError> {
        let id = Uuid::new_v4().to_string();
        if !matches!(method, "initialize" | "model/list") {
            args["commandId"] = json!(Uuid::now_v7());
            if !self.id.is_empty() {
                args["sessionId"] = json!(self.id);
            }
        }
        timeout(Duration::from_secs(20), async {
            self.io
                .send(&json!({"jsonrpc":"2.0","method":method,"params":args,"id":id}))
                .await?;
            loop {
                let event = self.read().await?;
                if event["id"] != id {
                    if event["method"].is_string() {
                        if self.pending.len() >= 2048 {
                            return Err(protocol("Muse Code 待处理事件过多"));
                        }
                        self.pending.push_back(event);
                    }
                    continue;
                }
                if let Some(err) = event.get("error") {
                    let kind = text(&err["data"], "kind");
                    if matches!(kind, "sessionNotFound" | "notFound") && method == "session/resume"
                    {
                        return Err(AgentError::SessionNotFound {
                            native_session_id: Some(self.id.clone()),
                            message: "Muse Code 会话已不存在".into(),
                        });
                    }
                    if matches!(
                        kind,
                        "notAuthenticated" | "unauthorized" | "authenticationRequired"
                    ) {
                        return Err(AgentError::AuthRequired {
                            message: "请在主机上运行 muse login，或在实例中设置 META_API_KEY"
                                .into(),
                        });
                    }
                    return Err(AgentError::Protocol {
                        code: err["code"].as_i64(),
                        message: format!("Muse Code 拒绝了 {method} 请求"),
                    });
                }
                return event
                    .get("result")
                    .cloned()
                    .ok_or_else(|| protocol("Muse Code 未返回结果"));
            }
        })
        .await
        .map_err(|_| AgentError::Timeout {
            message: format!("Muse Code {method} 等待超时"),
        })?
    }
}

impl MuseAdapter {
    #[must_use]
    pub fn with_process_tree(tree: ProcessTreeRegistry) -> Self {
        Self {
            tree: Some(tree),
            ..Default::default()
        }
    }
    fn cached(&self, cfg: &AgentLaunchConfig) -> Option<Vec<AgentModelOption>> {
        self.catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&fingerprint(cfg))
            .filter(|(at, _)| at.elapsed() < Duration::from_secs(300))
            .map(|(_, items)| items.clone())
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<AdapterSessionHandle, AgentError> {
        if req.fork_session || !req.launch_config.disallowed_tools.is_empty() {
            return Err(AgentError::InvalidConfig {
                message: "当前 Muse Code 会话不支持分叉或自定义工具限制".into(),
            });
        }
        let mut host = Msp::open(
            &req.launch_config,
            &req.cwd,
            self.tree.as_ref(),
            Some(&req.policy),
        )
        .await?;
        let (mode, profile) = permissions(&req.policy);
        let model = req
            .policy
            .model_id
            .as_deref()
            .filter(|m| !m.is_empty() && *m != "default");
        if let Some(id) = req.resume_native_session_id {
            host.id = id.clone();
            let response = host
                .call(
                    "session/resume",
                    json!({"excludeItems":true,"permissionProfile":profile}),
                )
                .await?;
            if response["session"]["sessionId"] != id {
                return Err(protocol("Muse 恢复了不同的会话"));
            }
            let applied = host
                .call("session/setApprovalMode", json!({"mode":mode}))
                .await?;
            if applied["effectiveMode"]["mode"] != mode {
                return Err(protocol("Muse 未应用当前审批策略"));
            }
            if let Some(model) = model
                && response["session"]["modelId"] != model
            {
                host.call("session/setModel", json!({"model":{"modelId":model}}))
                    .await?;
            }
        } else {
            let mut args = json!({"approvalMode":mode,"permissionProfile":profile,"workspaceRoot":host.workspace});
            if let Some(id) = model {
                args["modelId"] = json!(id);
            }
            let response = host.call("session/start", args).await?;
            if response["session"]["approvalMode"]["mode"] != mode {
                return Err(protocol("Muse 未应用当前审批策略"));
            }
            host.id = text(&response["session"], "sessionId").into();
            if host.id.is_empty() {
                return Err(protocol("Muse Code 未提供会话 ID"));
            }
        }
        let native_session_id = Some(host.id.clone());
        let session_id = req.host_session_id;
        self.sessions
            .insert(session_id.clone(), tokio::sync::Mutex::new(host));
        Ok(AdapterSessionHandle {
            session_id,
            native_session_id,
            live_only: false,
        })
    }
}
impl AgentAdapter for MuseAdapter {
    fn id(&self) -> &str {
        "muse"
    }
    fn display_name(&self) -> &str {
        "Muse Code"
    }
    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            reasoning: true,
            tool_calls: true,
            tool_approvals: true,
            interactive_questions: true,
            graceful_interrupt: true,
            model_selection: true,
            session_resume: true,
            effort_levels: true,
            ..Default::default()
        }
    }
    fn execution_modes(&self) -> Vec<PermissionMode> {
        vec![
            PermissionMode::ApprovalRequired,
            PermissionMode::Auto,
            PermissionMode::FullAccess,
        ]
    }
    fn detect<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async move {
            let bin = runtime::binary(cfg, "muse")?;
            let version = runtime::version(cfg, &bin).await?;
            Ok(AgentDetection {
                available: true,
                version: Some(version),
                binary_path: Some(bin),
                ..Default::default()
            })
        })
    }
    fn list_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move {
            if let Some(items) = self.cached(cfg) {
                return Ok(items);
            }
            let dir = cfg.profile_dir.clone().unwrap_or_else(std::env::temp_dir);
            let mut host = Msp::open(cfg, &dir, self.tree.as_ref(), None).await?;
            let response = host.call("model/list", json!({})).await?;
            let models = response["models"]
                .as_array()
                .ok_or_else(|| protocol("Muse 模型目录格式无效"))?
                .iter()
                .filter_map(|m| {
                    let id = m["modelId"].as_str()?;
                    let efforts = m["reasoningEffortVariants"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| {
                            let value = v["tier"].as_str()?;
                            Some(ModelEffortOption {
                                value: value.into(),
                                label: value.into(),
                            })
                        })
                        .collect();
                    Some(AgentModelOption {
                        id: id.into(),
                        display_name: m["displayLabel"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(id)
                            .into(),
                        context_window: m["contextLimit"].as_u64().and_then(|n| n.try_into().ok()),
                        efforts,
                        default_effort: m["defaultReasoningEffort"].as_str().map(str::to_owned),
                    })
                })
                .collect::<Vec<_>>();
            let mut cache = self
                .catalog
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(300));
            cache.insert(fingerprint(cfg), (Instant::now(), models.clone()));
            Ok(models)
        })
    }
    fn passive_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move { Ok(self.cached(cfg).unwrap_or_default()) })
    }
    fn invalidate_model_cache(&self, cfg: Option<&AgentLaunchConfig>) {
        let mut cache = self
            .catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(key) = cfg.map(fingerprint) {
            cache.remove(&key);
        } else {
            cache.clear();
        }
    }
    fn list_commands<'a>(
        &'a self,
        _: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn create_session<'a>(
        &'a self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(self.create(req))
    }
    fn send<'a>(
        &'a self,
        req: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            let session = self.sessions.get(&req.session_id)?;
            let guard = session.begin(&req.run_id)?;
            let mut msp = session.data.lock().await;
            if msp.policy.as_ref() != Some(&req.policy) {
                return Err(protocol("请使用新运行配置重新连接 Muse 会话"));
            }
            tokio::select! {
                biased;
                ()=req.cancel.cancelled()=>msp.cancel().await,
                ()=guard.signal.cancelled()=>msp.cancel().await,
                result=msp.prompt(&req,&*sink)=>result,
            }
        })
    }
    fn interrupt<'a>(
        &'a self,
        id: &'a str,
        run: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        self.sessions.interrupt(id, run);
        Box::pin(async { Ok(()) })
    }
    fn dispose<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        self.sessions.remove(id);
        Box::pin(async { Ok(()) })
    }
}
