//! OpenCode's HTTP and SSE protocol. Legacy `opencode-acp` records keep the ACP
//! adapter; no matching by executable name or rewriting existing session IDs.
mod api;
mod events;

use super::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, ExecutionPolicySnapshot,
    ProcessTreeRegistry, RunEventSink, SendTurnRequest, TurnOutcome, runtime,
};
pub(crate) use api::validate_url;
use api::{Service, external, problem};
use hyper::Method;
use pigcode_protocol::{AgentModelOption, ModelEffortOption, PermissionMode, RunId};
use runtime::{ManagedChild, Sessions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Weak;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

type ServerEntry = Arc<tokio::sync::Mutex<Weak<Service>>>;

type Fingerprint = [u8; 32];
type ModelCache = HashMap<Fingerprint, (Instant, Vec<AgentModelOption>)>;

#[derive(Default)]
pub struct OpenCodeAdapter {
    tree: Option<ProcessTreeRegistry>,
    sessions: Sessions<OpenSession>,
    models: Mutex<ModelCache>,
    servers: Mutex<HashMap<Fingerprint, ServerEntry>>,
}

struct OpenSession {
    service: Arc<Service>,
    id: String,
    cwd: PathBuf,
    policy: Mutex<ExecutionPolicySnapshot>,
}

fn fingerprint(config: &AgentLaunchConfig) -> Fingerprint {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(config).unwrap_or_default());
    let mut hash = Sha256::new();
    hash.update(&*bytes);
    if let Some(fp) = &config.account_fingerprint {
        hash.update(fp.as_bytes());
    }
    if let Some(path) = &config.effective_path {
        hash.update(path.as_encoded_bytes());
    }
    hash.finalize().into()
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn model(policy: &ExecutionPolicySnapshot, v2: bool) -> Result<Option<Value>, AgentError> {
    let Some(id) = policy
        .model_id
        .as_deref()
        .filter(|id| !id.is_empty() && *id != "default")
    else {
        return Ok(None);
    };
    let (provider, name) = id
        .split_once('/')
        .filter(|(provider, name)| !provider.is_empty() && !name.is_empty())
        .ok_or_else(|| AgentError::InvalidConfig {
            message: "OpenCode 模型需使用 provider/model 标识".into(),
        })?;
    let mut selection = if v2 {
        json!({"providerID":provider,"id":name})
    } else {
        json!({"providerID":provider,"modelID":name})
    };
    if v2 && let Some(effort) = policy.effort.as_deref() {
        selection["variant"] = json!(effort);
    }
    Ok(Some(selection))
}

fn permission_rules(policy: &ExecutionPolicySnapshot, v2: bool) -> Value {
    let full = policy.permission_mode == PermissionMode::FullAccess
        && !policy.plan_mode
        && !policy.enforce_host_approval_hooks;
    let action = if full { "allow" } else { "ask" };
    if v2 {
        json!([{"action":"*","resource":"*","effect":action}])
    } else {
        json!([{"permission":"*","pattern":"*","action":action}])
    }
}

impl OpenCodeAdapter {
    #[must_use]
    pub fn with_process_tree(tree: ProcessTreeRegistry) -> Self {
        Self {
            tree: Some(tree),
            ..Self::default()
        }
    }

    fn cached(&self, config: &AgentLaunchConfig) -> Option<Vec<AgentModelOption>> {
        self.models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&fingerprint(config))
            .filter(|(time, _)| time.elapsed() < Duration::from_secs(300))
            .map(|(_, data)| data.clone())
    }

    async fn connect(
        &self,
        config: &AgentLaunchConfig,
        cwd: &Path,
    ) -> Result<Arc<Service>, AgentError> {
        // A local service can serve multiple directories. Each active session
        // borrows it. With the last borrow gone, its child is reaped immediately.
        let key = fingerprint(config);
        let entry = {
            let mut servers = self
                .servers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            servers.retain(|_, entry| {
                Arc::strong_count(entry) > 1
                    || entry
                        .try_lock()
                        .is_ok_and(|service| service.strong_count() > 0)
            });
            servers.entry(key).or_default().clone()
        };
        let mut current = entry.lock().await;
        if let Some(service) = current.upgrade() {
            return Ok(service);
        }
        let service = Arc::new(Service::connect(config, cwd, self.tree.as_ref()).await?);
        *current = Arc::downgrade(&service);
        Ok(service)
    }

    async fn inspect(&self, cfg: &AgentLaunchConfig) -> Result<AgentDetection, AgentError> {
        let (version, path) = if external(cfg).is_some() {
            let service = self.connect(cfg, Path::new(".")).await?;
            (service.version.clone(), None)
        } else {
            let path = runtime::binary(cfg, "opencode")?;
            let version = runtime::version(cfg, &path).await?;
            api::check_version(&version)?;
            (version, Some(path))
        };
        Ok(AgentDetection {
            available: true,
            version: Some(version),
            binary_path: path,
            ..Default::default()
        })
    }

    async fn load_models(
        &self,
        cfg: &AgentLaunchConfig,
    ) -> Result<Vec<AgentModelOption>, AgentError> {
        if let Some(models) = self.cached(cfg) {
            return Ok(models);
        }
        let dir = cfg
            .profile_dir
            .as_deref()
            .filter(|p| p.is_dir())
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let service = self.connect(cfg, &dir).await?;
        // Never send the Pigcode profile path to a configured external server.
        let mut path = if service.v2 {
            "/api/model".to_owned()
        } else {
            "/provider".to_owned()
        };
        if external(cfg).is_none() {
            path.push('?');
            path.push_str(&service.location(&dir));
        }
        let reply = service.json(Method::GET, &path, None).await?;
        let mut models = parse_models(&reply, service.v2)?;
        // v2 can return a valid, empty snapshot before provider discovery has
        // settled. Never cache that initial empty response for five minutes.
        if service.v2 && (external(cfg).is_none() || models.is_empty()) {
            for wait in [140, 240, 480, 760] {
                tokio::time::sleep(Duration::from_millis(wait)).await;
                let snapshot = parse_models(&service.json(Method::GET, &path, None).await?, true)?;
                if !models.is_empty() && snapshot == models {
                    break;
                }
                models = snapshot;
            }
        }
        if models.is_empty() {
            return Ok(models);
        }
        let mut cache = self
            .models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retain(|_, (time, _)| time.elapsed() < Duration::from_secs(300));
        cache.insert(fingerprint(cfg), (Instant::now(), models.clone()));
        Ok(models)
    }

    async fn open(&self, req: CreateSessionRequest) -> Result<AdapterSessionHandle, AgentError> {
        if req.fork_session {
            return Err(AgentError::InvalidConfig {
                message: "此版本的 OpenCode 接入不支持会话分叉".into(),
            });
        }
        if !req.launch_config.disallowed_tools.is_empty() {
            return Err(AgentError::InvalidConfig {
                message: "此 OpenCode 运行要求的工具限制无法由服务端保证".into(),
            });
        }
        let service = self.connect(&req.launch_config, &req.cwd).await?;
        let v2 = service.v2;
        let selected = model(&req.policy, v2)?;
        let id = if let Some(native) = req.resume_native_session_id.as_ref() {
            if !valid_segment(native) {
                return Err(problem("OpenCode 会话 ID 无效"));
            }
            let path = if v2 {
                format!("/api/session/{native}")
            } else {
                format!("/session/{native}?{}", service.location(&req.cwd))
            };
            let found = service
                .json(Method::GET, &path, None)
                .await
                .map_err(|e| match e {
                    AgentError::Protocol {
                        code: Some(404), ..
                    } => AgentError::SessionNotFound {
                        native_session_id: Some(native.clone()),
                        message: "原 OpenCode 会话不存在".into(),
                    },
                    e => e,
                })?;
            let data = found.get("data").unwrap_or(&found);
            if data["id"].as_str() != Some(native) {
                return Err(problem("OpenCode 返回的会话与所请求的会话不一致"));
            }
            if !v2 {
                service
                    .json(
                        Method::PATCH,
                        &path,
                        Some(json!({"permission":permission_rules(&req.policy,false)})),
                    )
                    .await?;
            } else {
                service
                    .json(
                        Method::PATCH,
                        &path,
                        Some(json!({"permissions":permission_rules(&req.policy,true)})),
                    )
                    .await?;
                if let Some(model) = selected {
                    service
                        .json(
                            Method::POST,
                            &format!("{path}/model"),
                            Some(json!({"model":model})),
                        )
                        .await?;
                }
            }
            native.clone()
        } else {
            let (path, mut body) = if v2 {
                (
                    "/api/session".to_owned(),
                    json!({"location":{"directory":req.cwd},"permissions":permission_rules(&req.policy,true)}),
                )
            } else {
                (
                    format!("/session?{}", service.location(&req.cwd)),
                    json!({"permission":permission_rules(&req.policy,false)}),
                )
            };
            if v2 {
                if let Some(model) = selected {
                    body["model"] = model;
                }
                if req.policy.plan_mode {
                    body["agent"] = json!("plan");
                }
            }
            let reply = service.json(Method::POST, &path, Some(body)).await?;
            reply.get("data").unwrap_or(&reply)["id"]
                .as_str()
                .filter(|s| valid_segment(s))
                .ok_or_else(|| problem("OpenCode 没有返回会话 ID"))?
                .to_owned()
        };
        let session_id = req.host_session_id;
        self.sessions.insert(
            session_id.clone(),
            OpenSession {
                service,
                id: id.clone(),
                cwd: req.cwd,
                policy: Mutex::new(req.policy),
            },
        );
        Ok(AdapterSessionHandle {
            session_id,
            native_session_id: Some(id),
            live_only: false,
        })
    }
}

fn parse_models(reply: &Value, v2: bool) -> Result<Vec<AgentModelOption>, AgentError> {
    let mut result = Vec::new();
    let mut add = |provider: &str, id: &str, item: &Value| {
        if id.is_empty()
            || provider.is_empty()
            || item["enabled"] == false
            || item["status"] == "deprecated"
        {
            return;
        }
        let variants = &item["variants"];
        let mut efforts = Vec::new();
        if let Some(list) = variants.as_array() {
            for variant in list {
                if let Some(v) = variant["id"].as_str() {
                    efforts.push(ModelEffortOption {
                        value: v.into(),
                        label: v.into(),
                    });
                }
            }
        } else if let Some(obj) = variants.as_object() {
            for v in obj.keys() {
                efforts.push(ModelEffortOption {
                    value: v.clone(),
                    label: v.clone(),
                });
            }
        }
        result.push(AgentModelOption {
            id: format!("{provider}/{id}"),
            display_name: item["name"].as_str().unwrap_or(id).to_owned(),
            context_window: item
                .pointer("/limit/context")
                .and_then(Value::as_u64)
                .and_then(|n| n.try_into().ok()),
            efforts,
            default_effort: None,
        });
    };
    if v2 {
        for model in reply["data"]
            .as_array()
            .ok_or_else(|| problem("OpenCode 模型目录格式无效"))?
        {
            add(
                model["providerID"].as_str().unwrap_or(""),
                model["id"].as_str().unwrap_or(""),
                model,
            );
        }
    } else {
        for provider in reply["all"]
            .as_array()
            .ok_or_else(|| problem("OpenCode 1.x 模型目录格式无效"))?
        {
            let Some(id) = provider["id"].as_str() else {
                continue;
            };
            if reply["connected"]
                .as_array()
                .is_some_and(|items| !items.iter().any(|v| v == id))
            {
                continue;
            }
            if let Some(models) = provider["models"].as_object() {
                for (name, v) in models {
                    add(id, name, v);
                }
            }
        }
    }
    Ok(result)
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> &str {
        "opencode"
    }
    fn display_name(&self) -> &str {
        "OpenCode"
    }
    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            reasoning: true,
            tool_calls: true,
            tool_approvals: true,
            interactive_questions: true,
            graceful_interrupt: true,
            session_resume: true,
            model_selection: true,
            effort_levels: true,
            plan_mode: true,
            ..Default::default()
        }
    }
    fn detect<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async move {
            Ok(self.inspect(cfg).await.unwrap_or_else(|e| AgentDetection {
                available: false,
                reason: Some(e.to_string()),
                ..Default::default()
            }))
        })
    }
    fn list_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(self.load_models(cfg))
    }
    fn passive_models<'a>(
        &'a self,
        cfg: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move { Ok(self.cached(cfg).unwrap_or_default()) })
    }
    fn invalidate_model_cache(&self, cfg: Option<&AgentLaunchConfig>) {
        let mut guard = self
            .models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(c) = cfg {
            guard.remove(&fingerprint(c));
        } else {
            guard.clear();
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
            let run = &session.data;
            tokio::select! {
                biased;
                ()=guard.signal.cancelled()=>run.interrupt().await,
                ()=req.cancel.cancelled()=>run.interrupt().await,
                res=run.prompt(&req,&*sink)=>res,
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
