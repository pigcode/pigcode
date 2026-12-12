//! Pi's line-oriented RPC protocol. A separate CLI process owns each turn, and
//! persisted Pi sessions are scoped to this profile and instance.
mod rpc;
use super::runtime::{self, Fingerprint, Sessions, fingerprint, protocol};
use super::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, ExecutionPolicySnapshot,
    ProcessTreeRegistry, RunEventSink, SendTurnRequest, TurnOutcome,
};
use pigcode_protocol::{AgentModelOption, ModelEffortOption, PermissionMode, RunId};
use rpc::PiRpc;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Default)]
pub struct PiAdapter {
    tree: Option<ProcessTreeRegistry>,
    sessions: Sessions<tokio::sync::Mutex<PiRpc>>,
    inventory: Mutex<HashMap<Fingerprint, Inventory>>,
}

#[derive(Clone)]
struct Inventory {
    time: Instant,
    models: Vec<AgentModelOption>,
    commands: Vec<AgentSlashCommand>,
}

pub(crate) fn validate_args(args: &[String]) -> Result<(), AgentError> {
    let mut provider = false;
    let mut model = false;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--no-themes"
            | "--no-skills"
            | "--no-prompt-templates"
            | "--no-extensions"
            | "--no-context-files"
            | "--no-approve"
            | "--offline" => {}
            "--model"
            | "--provider"
            | "--thinking"
            | "--models"
            | "--append-system-prompt"
            | "--skill"
            | "--prompt-template" => {
                if !args.next().is_some_and(|value| {
                    !value.is_empty() && !value.starts_with('-') && !value.contains('\0')
                }) {
                    return Err(AgentError::InvalidConfig {
                        message: format!("请为 Pi 的 {flag} 指定参数"),
                    });
                }
                provider |= flag == "--provider";
                model |= flag == "--model";
            }
            _ => {
                return Err(AgentError::InvalidConfig {
                    message: "Pi 的运行模式、会话、扩展与工具参数由主机管理，请检查启动参数".into(),
                });
            }
        }
    }
    if provider && !model {
        return Err(AgentError::InvalidConfig {
            message: "Pi 的 --provider 需要与 --model 一起使用".into(),
        });
    }
    Ok(())
}

fn parse_inventory(models: &Value, commands: &Value) -> Result<Inventory, AgentError> {
    let models = models["models"]
        .as_array()
        .ok_or_else(|| protocol("Pi 没有返回模型目录"))?
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            let provider = m["provider"].as_str()?;
            let efforts = if m["reasoning"] == true {
                ["off", "minimal", "low", "medium", "high", "xhigh"]
                    .into_iter()
                    .map(|v| ModelEffortOption {
                        label: v.into(),
                        value: v.into(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Some(AgentModelOption {
                id: format!("{provider}/{id}"),
                display_name: m["name"].as_str().unwrap_or(id).to_owned(),
                context_window: m["contextWindow"].as_u64().and_then(|v| v.try_into().ok()),
                efforts,
                default_effort: None,
            })
        })
        .collect();
    let commands = commands["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(AgentSlashCommand {
                name: item["name"].as_str()?.to_owned(),
                description: item["description"].as_str().map(str::to_owned),
                argument_hint: None,
            })
        })
        .collect();
    Ok(Inventory {
        time: Instant::now(),
        models,
        commands,
    })
}

fn session_dir(config: &AgentLaunchConfig) -> Result<PathBuf, AgentError> {
    let dir = config
        .profile_dir
        .as_ref()
        .ok_or_else(|| AgentError::InvalidConfig {
            message: "Pi 需要主机配置目录".into(),
        })?;
    let id = config.instance_id.as_deref().unwrap_or("pi");
    if !pigcode_protocol::methods::valid_new_instance_id(id) {
        return Err(AgentError::InvalidConfig {
            message: "Pi 实例 ID 无效".into(),
        });
    }
    let result = dir.join("pi-sessions").join(id);
    crate::config::ensure_private_dir(&result).map_err(|e| AgentError::Process {
        message: e.to_string(),
    })?;
    Ok(result)
}

fn session_missing(id: &str) -> AgentError {
    AgentError::SessionNotFound {
        native_session_id: Some(id.into()),
        message: "此主机中没有找到对应的 Pi 会话".into(),
    }
}
fn session_arg(dir: &Path, id: &str) -> Result<PathBuf, AgentError> {
    let _uuid = Uuid::parse_str(id).map_err(|_| session_missing(id))?;
    let suffix = format!("_{id}.jsonl");
    std::fs::read_dir(dir)
        .map_err(|_| session_missing(id))?
        .flatten()
        .find(|f| {
            f.file_name().to_string_lossy().ends_with(&suffix)
                && f.file_type().is_ok_and(|ft| ft.is_file())
        })
        .map(|f| f.path())
        .ok_or_else(|| session_missing(id))
}

impl PiAdapter {
    #[must_use]
    pub fn with_process_tree(tree: ProcessTreeRegistry) -> Self {
        Self {
            tree: Some(tree),
            ..Self::default()
        }
    }
    fn cached(&self, cfg: &AgentLaunchConfig) -> Option<Inventory> {
        self.inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&fingerprint(cfg))
            .filter(|v| v.time.elapsed() < Duration::from_secs(300))
            .cloned()
    }
    async fn inventory(&self, cfg: &AgentLaunchConfig) -> Result<Inventory, AgentError> {
        validate_args(&cfg.launch_args)?;
        if let Some(info) = self.cached(cfg) {
            return Ok(info);
        }
        let dir = cfg.profile_dir.clone().unwrap_or_else(std::env::temp_dir);
        let mut pipe = PiRpc::open(cfg, &dir, None, self.tree.as_ref())?;
        let models = pipe.call("get_available_models", json!({})).await?;
        let commands = pipe.call("get_commands", json!({})).await?;
        let inventory = parse_inventory(&models, &commands)?;
        let mut cache = self
            .inventory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retain(|_, i| i.time.elapsed() < Duration::from_secs(300));
        cache.insert(fingerprint(cfg), inventory.clone());
        Ok(inventory)
    }
    async fn create(&self, req: CreateSessionRequest) -> Result<AdapterSessionHandle, AgentError> {
        let cfg = &req.launch_config;
        validate_args(&cfg.launch_args)?;
        if req.fork_session {
            return Err(AgentError::InvalidConfig {
                message: "Pi 暂不支持分叉会话".into(),
            });
        }
        let mut connection = PiRpc::open(cfg, &req.cwd, Some(&req), self.tree.as_ref())?;
        let state = connection.call("get_state", json!({})).await?;
        if !connection.approval_ready() {
            return Err(AgentError::Unavailable {
                message: "Pi 未加载审批扩展，已停止本次运行".into(),
            });
        }
        let native = state["sessionId"]
            .as_str()
            .ok_or_else(|| protocol("Pi 没有返回会话 ID"))?;
        if let Some(id) = req.resume_native_session_id.as_deref()
            && native != id
        {
            return Err(session_missing(id));
        }
        connection.select_model(&req.policy).await?;
        let session_id = req.host_session_id;
        self.sessions
            .insert(session_id.clone(), tokio::sync::Mutex::new(connection));
        Ok(AdapterSessionHandle {
            session_id,
            native_session_id: Some(native.into()),
            live_only: false,
        })
    }
}

impl AgentAdapter for PiAdapter {
    fn id(&self) -> &str {
        "pi"
    }
    fn display_name(&self) -> &str {
        "Pi"
    }
    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            reasoning: true,
            tool_calls: true,
            tool_approvals: true,
            interactive_questions: true,
            session_resume: true,
            model_selection: true,
            effort_levels: true,
            graceful_interrupt: true,
            ..Default::default()
        }
    }
    fn handles_images(&self) -> bool {
        true
    }
    fn execution_modes(&self) -> Vec<PermissionMode> {
        vec![
            PermissionMode::ApprovalRequired,
            PermissionMode::AutoAcceptEdits,
            PermissionMode::FullAccess,
        ]
    }
    fn detect<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async move {
            let program = runtime::binary(cfg, "pi")?;
            let version = runtime::version(cfg, &program).await?;
            if crate::capabilities::compare_semver(&version, "0.84.3")
                == Some(std::cmp::Ordering::Less)
            {
                return Err(AgentError::Unavailable {
                    message: "请将 Pi 升级至 0.84.3 或更高版本".into(),
                });
            }
            Ok(AgentDetection {
                available: true,
                version: Some(version),
                binary_path: Some(program),
                ..Default::default()
            })
        })
    }
    fn list_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move { Ok(self.inventory(cfg).await?.models) })
    }
    fn passive_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move { Ok(self.cached(cfg).map(|i| i.models).unwrap_or_default()) })
    }
    fn invalidate_model_cache(&self, cfg: Option<&AgentLaunchConfig>) {
        let mut cache = self
            .inventory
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
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async move { Ok(self.cached(cfg).map(|i| i.commands).unwrap_or_default()) })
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
            let mut connection = session.data.lock().await;
            if connection.policy.as_ref() != Some(&req.policy) {
                return Err(AgentError::InvalidConfig {
                    message: "Pi 会话的运行策略已改变，请重新启动会话".into(),
                });
            }
            tokio::select! {
                biased;
                ()=req.cancel.cancelled()=>connection.abort().await,
                ()=guard.signal.cancelled()=>connection.abort().await,
                res=connection.prompt(&req,&*sink)=>res,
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
