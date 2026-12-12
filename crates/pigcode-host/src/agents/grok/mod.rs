//! Grok Build uses the vendor's local Cursor SDK, not the retired Grok ACP
//! provider. The Node worker uses only the SDK installed on the selected host.
use super::runtime::{self, Fingerprint, JsonLines, Sessions, fingerprint, protocol};
use super::{
    AdapterSessionHandle, AgentAdapter, AgentAuthStatus, AgentDetection, AgentError, AgentEvent,
    AgentFeatures, AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest,
    ExecutionPolicySnapshot, ProcessTreeRegistry, RunEventSink, SendTurnRequest, TurnOutcome,
    TurnUsageStats,
};
use pigcode_protocol::{AgentModelOption, DeltaKind, PermissionMode, RunId};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::timeout;

type Models = HashMap<Fingerprint, (Instant, Vec<AgentModelOption>)>;
const WORKER: &str = include_str!("worker.mjs");
const NEED_LOGIN: &str = "请登录 Grok Build 或在实例中配置 CURSOR_API_KEY";

#[derive(Default)]
pub struct GrokBuildAdapter {
    tree: Option<ProcessTreeRegistry>,
    sessions: Sessions<tokio::sync::Mutex<GrokSession>>,
    models: Mutex<Models>,
}
struct GrokSession {
    id: String,
    rpc: JsonLines,
    policy: ExecutionPolicySnapshot,
}
struct Launch {
    node: PathBuf,
    args: Vec<String>,
    home: PathBuf,
}

fn setup_error() -> AgentError {
    AgentError::Unavailable{
    message:"需要主机上的 Node.js 22.13+ 和单独安装的 @cursor/sdk 1.x。请在主机配置目录的 tools/grok-build 下安装 SDK 和 zod。".into()
}
}

pub(crate) fn account_home(profile: &Path, id: &str) -> PathBuf {
    crate::capabilities::instance_auth::allocate_managed_instance_dir(
        profile,
        crate::capabilities::InstanceProviderKind::GrokBuild,
        id,
    )
}

fn launch(config: &AgentLaunchConfig, action: &str) -> Result<Launch, AgentError> {
    let node = runtime::binary(config, "node").map_err(|_| setup_error())?;
    let profile = config.profile_dir.as_deref().ok_or_else(setup_error)?;
    let home = account_home(profile, config.instance_id.as_deref().unwrap_or("cursor"));
    let package = Path::new("node_modules/@cursor/sdk/package.json");
    let root = config
        .env
        .get("PIGCODE_GROK_SDK_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("PIGCODE_GROK_SDK_DIR").map(PathBuf::from));
    let global = node.canonicalize().ok().and_then(|n| {
        n.parent().map(|p| {
            if cfg!(windows) {
                p.to_path_buf()
            } else {
                p.join("../lib")
            }
        })
    });
    let manifest = [Some(profile.join("tools/grok-build")), root, global]
        .into_iter()
        .flatten()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(package))
        .find(|p| p.is_file())
        .ok_or_else(setup_error)?;
    crate::config::ensure_private_dir(&home).map_err(|_| setup_error())?;
    let args = vec![
        "--input-type=module".into(),
        "--eval".into(),
        WORKER.into(),
        "--".into(),
        manifest.to_string_lossy().into_owned(),
        home.to_string_lossy().into_owned(),
        action.into(),
    ];
    Ok(Launch { node, args, home })
}

pub(crate) fn login(config: &AgentLaunchConfig) -> Result<(PathBuf, Vec<String>), AgentError> {
    let job = launch(config, "login")?;
    Ok((job.node, job.args))
}
fn failure() -> AgentError {
    protocol("Grok Build 请求未完成，请检查 SDK 版本、登录和模型权限")
}
async fn receive(pipe: &mut JsonLines) -> Result<Value, AgentError> {
    let message = pipe.read().await?;
    if message["type"] == "failed" {
        return Err(failure());
    }
    Ok(message)
}

impl GrokBuildAdapter {
    #[must_use]
    pub fn with_process_tree(tree: ProcessTreeRegistry) -> Self {
        Self {
            tree: Some(tree),
            ..Default::default()
        }
    }

    async fn start(
        &self,
        config: &AgentLaunchConfig,
        action: &str,
    ) -> Result<(JsonLines, AgentDetection), AgentError> {
        let job = launch(config, action)?;
        let version = runtime::version(config, &job.node).await?;
        if crate::capabilities::compare_semver(&version, "22.13.0")
            != Some(std::cmp::Ordering::Greater)
            && version != "22.13.0"
        {
            return Err(setup_error());
        }
        let mut cmd = runtime::command(config, &job.node, &job.args);
        cmd.current_dir(&job.home)
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH");
        if !config.env.contains_key("CURSOR_API_KEY") {
            cmd.env_remove("CURSOR_API_KEY");
        }
        let mut pipe = JsonLines::open(
            cmd,
            self.tree.as_ref(),
            "cursor",
            config.instance_id.as_deref(),
        )?;
        let info = timeout(Duration::from_secs(10), receive(&mut pipe))
            .await
            .map_err(|_| setup_error())??;
        if info["type"] != "ready" {
            return Err(setup_error());
        }
        let logged_in = info["loggedIn"] == true;
        if action != "status" && !logged_in {
            return Err(AgentError::AuthRequired {
                message: NEED_LOGIN.into(),
            });
        }
        Ok((
            pipe,
            AgentDetection {
                available: true,
                version: info["version"].as_str().map(str::to_owned),
                binary_path: Some(job.node),
                auth: Some(AgentAuthStatus {
                    logged_in,
                    ..Default::default()
                }),
                reason: (!logged_in).then(|| NEED_LOGIN.into()),
            },
        ))
    }

    async fn open(&self, req: CreateSessionRequest) -> Result<AdapterSessionHandle, AgentError> {
        // The SDK exposes auto-review, not a callback for host-mediated approvals.
        if !self.execution_modes().contains(&req.policy.permission_mode)
            || req.policy.enforce_host_approval_hooks
            || !req.launch_config.disallowed_tools.is_empty()
            || req.fork_session
        {
            return Err(AgentError::InvalidConfig {
                message: "Grok Build 不提供逐次审批接口，请选择支持所需权限模式的实例".into(),
            });
        }
        let (mut rpc, _) = self.start(&req.launch_config, "agent").await?;
        let mode =
            if req.policy.permission_mode == PermissionMode::FullAccess && !req.policy.plan_mode {
                "full"
            } else {
                "review"
            };
        let model = req
            .policy
            .model_id
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "default");
        rpc.send(&json!({"action":"open","cwd":req.cwd,"plan":req.policy.plan_mode,"mode":mode,"model":model,"resume":req.resume_native_session_id})).await?;
        let reply = timeout(Duration::from_secs(45), receive(&mut rpc))
            .await
            .map_err(|_| failure())??;
        let id = reply["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(failure)?
            .to_owned();
        if req
            .resume_native_session_id
            .is_some_and(|previous| previous != id)
        {
            return Err(protocol("Grok Build 未能恢复指定会话"));
        }
        let session_id = req.host_session_id;
        self.sessions.insert(
            session_id.clone(),
            tokio::sync::Mutex::new(GrokSession {
                id: id.clone(),
                rpc,
                policy: req.policy,
            }),
        );
        Ok(AdapterSessionHandle {
            session_id,
            native_session_id: Some(id),
            live_only: false,
        })
    }
}

impl GrokSession {
    async fn cancel(&mut self) -> Result<TurnOutcome, AgentError> {
        let _result = timeout(Duration::from_secs(3), async {
            self.rpc.send(&json!({"action":"cancel"})).await?;
            while receive(&mut self.rpc).await?["type"] != "cancelled" {}
            Ok::<(), AgentError>(())
        })
        .await;
        Err(AgentError::Interrupted {
            reason: "Grok Build 已中断".into(),
        })
    }
    async fn send(
        &mut self,
        req: &SendTurnRequest,
        sink: &dyn RunEventSink,
    ) -> Result<TurnOutcome, AgentError> {
        if req.policy != self.policy || !req.attachments.is_empty() {
            return Err(AgentError::InvalidConfig {
                message: "此会话的运行配置已变化或附件不受支持".into(),
            });
        }
        self.rpc
            .send(&json!({"action":"prompt","prompt":req.prompt}))
            .await?;
        let mut full = String::new();
        loop {
            let event = receive(&mut self.rpc).await?;
            let value = |key: &str| event[key].as_str().unwrap_or_default().to_owned();
            match value("type").as_str() {
                "text" | "reasoning" => {
                    let delta = value("text");
                    let kind = if event["type"] == "text" {
                        full.push_str(&delta);
                        DeltaKind::Text
                    } else {
                        DeltaKind::Reasoning
                    };
                    sink.emit(AgentEvent::Delta {
                        kind,
                        delta,
                        tool_id: None,
                        parent_tool_use_id: None,
                    })
                    .await?;
                }
                "tool" if event["status"] == "running" => {
                    sink.emit(AgentEvent::ToolStarted {
                        tool_id: value("id"),
                        tool_name: value("name"),
                        summary: None,
                        input: event.get("args").cloned(),
                        parent_tool_use_id: None,
                    })
                    .await?
                }
                "tool" => {
                    sink.emit(AgentEvent::ToolCompleted {
                        tool_id: value("id"),
                        tool_name: value("name"),
                        is_error: event["status"] == "error",
                        output: event.get("result").map(ToString::to_string),
                        parent_tool_use_id: None,
                    })
                    .await?
                }
                "end" => {
                    if event["status"] == "cancelled" {
                        return Err(AgentError::Interrupted {
                            reason: "Grok Build 已中断".into(),
                        });
                    }
                    if event["status"] != "finished" {
                        return Err(failure());
                    }
                    let get = |key: &str| event["usage"][key].as_u64().unwrap_or_default();
                    let usage = TurnUsageStats {
                        input_tokens: get("inputTokens"),
                        output_tokens: get("outputTokens"),
                        cached_input_tokens: get("cacheReadTokens"),
                        cache_creation_tokens: get("cacheWriteTokens"),
                        reasoning_tokens: get("reasoningTokens"),
                        ..Default::default()
                    };
                    if let Some(result) = event["result"].as_str().filter(|s| !s.is_empty()) {
                        full = result.into();
                    }
                    return Ok(TurnOutcome {
                        native_session_id: Some(self.id.clone()),
                        final_text: Some(full),
                        stop_reason: Some("finished".into()),
                        usage: usage.has_data().then_some(usage),
                        dispose_after_turn: true,
                    });
                }
                _ => {}
            }
        }
    }
}

impl AgentAdapter for GrokBuildAdapter {
    fn id(&self) -> &str {
        "cursor"
    }
    fn display_name(&self) -> &str {
        "Grok Build"
    }
    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            reasoning: true,
            plan_mode: true,
            tool_calls: true,
            graceful_interrupt: true,
            model_selection: true,
            session_resume: true,
            ..Default::default()
        }
    }
    fn execution_modes(&self) -> Vec<PermissionMode> {
        if cfg!(windows) {
            vec![PermissionMode::FullAccess]
        } else {
            vec![PermissionMode::Auto, PermissionMode::FullAccess]
        }
    }
    fn detect<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async move { self.start(cfg, "status").await.map(|(_, status)| status) })
    }
    fn list_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move {
            let (mut rpc, _) = self.start(cfg, "models").await?;
            let response = timeout(Duration::from_secs(25), receive(&mut rpc))
                .await
                .map_err(|_| failure())??;
            let items = response["models"]
                .as_array()
                .ok_or_else(failure)?
                .iter()
                .filter_map(|item| {
                    let id = item["id"].as_str()?;
                    Some(AgentModelOption {
                        id: id.into(),
                        display_name: item["displayName"].as_str().unwrap_or(id).into(),
                        context_window: None,
                        efforts: Vec::new(),
                        default_effort: None,
                    })
                })
                .collect::<Vec<_>>();
            let mut cache = self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(300));
            cache.insert(fingerprint(cfg), (Instant::now(), items.clone()));
            Ok(items)
        })
    }
    fn passive_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move {
            Ok(self
                .models
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&fingerprint(cfg))
                .filter(|(at, _)| at.elapsed() < Duration::from_secs(300))
                .map(|(_, m)| m.clone())
                .unwrap_or_default())
        })
    }
    fn invalidate_model_cache(&self, cfg: Option<&AgentLaunchConfig>) {
        let mut cache = self
            .models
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
        Box::pin(self.open(req))
    }
    fn send<'a>(
        &'a self,
        req: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            let session = self.sessions.get(&req.session_id)?;
            let guard = session.begin(&req.run_id)?;
            let mut sdk = session.data.lock().await;
            tokio::select! {
                biased;
                ()=req.cancel.cancelled()=>sdk.cancel().await,
                ()=guard.signal.cancelled()=>sdk.cancel().await,
                result=sdk.send(&req,&*sink)=>result,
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
