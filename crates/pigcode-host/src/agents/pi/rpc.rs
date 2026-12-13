use super::*;
use crate::agents::{
    AgentEvent, ApprovalRequest, QuestionRequest, TurnUsageStats, runtime::JsonLines,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, DeltaKind, QuestionItem, QuestionOption,
};
use std::time::Duration;
use tempfile::NamedTempFile;

pub(super) struct PiRpc {
    io: JsonLines,
    pub policy: Option<ExecutionPolicySnapshot>,
    hook: Option<NamedTempFile>,
    ready: bool,
}

impl PiRpc {
    pub fn open(
        cfg: &AgentLaunchConfig,
        cwd: &Path,
        req: Option<&CreateSessionRequest>,
        tree: Option<&ProcessTreeRegistry>,
    ) -> Result<Self, AgentError> {
        let bin = runtime::binary(cfg, "pi")?;
        let mut args = vec!["--mode".to_owned(), "rpc".into()];
        args.extend(cfg.launch_args.clone());
        let mut hook = None;
        if let Some(request) = req {
            let dir = session_dir(cfg)?;
            args.extend(["--session-dir".into(), dir.to_string_lossy().into_owned()]);
            if let Some(id) = &request.resume_native_session_id {
                args.extend([
                    "--session".into(),
                    session_arg(&dir, id)?.to_string_lossy().into_owned(),
                ]);
            }
            if request.policy.permission_mode != PermissionMode::FullAccess
                || request.policy.enforce_host_approval_hooks
                || !cfg.disallowed_tools.is_empty()
                || request.policy.plan_mode
            {
                // Only the explicitly loaded extension may broker tools in a
                // supervised session. Require its ready signal before any prompt.
                let ext = tempfile::Builder::new()
                    .prefix("pigcode-pi-")
                    .suffix(".ts")
                    .tempfile()
                    .map_err(|_| protocol("无法创建 Pi 审批扩展"))?;
                std::fs::write(ext.path(), include_bytes!("approval.ts"))
                    .map_err(|_| protocol("无法写入 Pi 审批扩展"))?;
                args.extend([
                    "--no-extensions".into(),
                    "--extension".into(),
                    ext.path().to_string_lossy().into_owned(),
                ]);
                hook = Some(ext);
            }
            if request.policy.plan_mode {
                args.extend(["--tools".into(), "read,ls,find,grep".into()]);
            }
            if let Some(extra) = &cfg.append_system_prompt {
                args.extend(["--append-system-prompt".into(), extra.clone()]);
            }
        } else {
            args.extend(
                [
                    "--no-session",
                    "--offline",
                    "--no-extensions",
                    "--no-context-files",
                    "--no-tools",
                    "--no-skills",
                    "--no-prompt-templates",
                ]
                .map(str::to_owned),
            );
        }
        let mut cmd = runtime::command(cfg, &bin, &args);
        cmd.current_dir(cwd).env("PI_SKIP_VERSION_CHECK", "1");
        let io = JsonLines::open(cmd, tree, "pi", cfg.instance_id.as_deref())?;
        Ok(Self {
            io,
            policy: req.map(|r| r.policy.clone()),
            ready: hook.is_none(),
            hook,
        })
    }
    pub fn approval_ready(&self) -> bool {
        self.ready
    }

    pub async fn call(&mut self, kind: &str, mut value: Value) -> Result<Value, AgentError> {
        let id = Uuid::new_v4().to_string();
        value["type"] = json!(kind);
        value["id"] = json!(&id);
        timeout(Duration::from_secs(20), async {
            self.io.send(&value).await?;
            loop {
                let event = self.io.read().await?;
                if event["type"] == "extension_ui_request" {
                    self.ui(&event, None).await?;
                }
                if event["type"] != "response" || event["id"] != id {
                    continue;
                }
                if event["success"] != true {
                    return Err(protocol(format!(
                        "Pi 的 {kind} 请求失败，请检查模型、账号或版本"
                    )));
                }
                return Ok(event.get("data").cloned().unwrap_or(Value::Null));
            }
        })
        .await
        .map_err(|_| AgentError::Timeout {
            message: format!("Pi 的 {kind} 请求超时"),
        })?
    }

    pub async fn select_model(
        &mut self,
        policy: &ExecutionPolicySnapshot,
    ) -> Result<(), AgentError> {
        if let Some(name) = policy
            .model_id
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "default")
        {
            let inventory = self.call("get_available_models", json!({})).await?;
            let options = inventory["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| {
                    let id = field(m, "id");
                    let provider = field(m, "provider");
                    name == format!("{provider}/{id}") || name == id
                })
                .collect::<Vec<_>>();
            let [selected] = options.as_slice() else {
                return Err(AgentError::InvalidConfig {
                    message: "所选 Pi 模型不存在或名称不唯一".into(),
                });
            };
            self.call(
                "set_model",
                json!({"provider":selected["provider"],"modelId":selected["id"]}),
            )
            .await?;
        }
        if let Some(level) = policy
            .effort
            .as_deref()
            .filter(|v| !v.is_empty() && *v != "default")
        {
            self.call("set_thinking_level", json!({"level":level}))
                .await?;
        }
        Ok(())
    }

    pub async fn abort(&mut self) -> Result<TurnOutcome, AgentError> {
        let _sent = timeout(
            Duration::from_secs(2),
            self.io.send(&json!({"type":"abort"})),
        )
        .await;
        Err(AgentError::Interrupted {
            reason: "Pi 运行已中断".into(),
        })
    }

    pub async fn prompt(
        &mut self,
        req: &SendTurnRequest,
        sink: &dyn RunEventSink,
    ) -> Result<TurnOutcome, AgentError> {
        let id = Uuid::new_v4().to_string();
        let mut prompt = json!({"type":"prompt","id":id,"message":req.prompt});
        if !req.attachments.is_empty() {
            let mut images = Vec::new();
            for image in &req.attachments {
                let data = tokio::fs::read(&image.path)
                    .await
                    .map_err(|_| protocol("无法读取图片附件"))?;
                images.push(json!({"type":"image","mimeType":image.meta.mime_type,"data":STANDARD.encode(data)}));
            }
            prompt["images"] = Value::Array(images);
        }
        self.io.send(&prompt).await?;
        let mut text = String::new();
        let mut current = String::new();
        let mut usage = TurnUsageStats::default();
        let mut failed = false;
        loop {
            let event = self.io.read().await?;
            match field(&event, "type") {
                "response" if event["id"] == id && event["success"] != true => {
                    return Err(protocol("Pi 拒绝了本次请求，请检查登录和模型设置"));
                }
                "extension_ui_request" => self.ui(&event, Some(req)).await?,
                "extension_error" if self.hook.is_some() => {
                    return Err(protocol("Pi 审批扩展发生错误，已停止本次运行"));
                }
                "message_start" if event["message"]["role"] == "assistant" => current.clear(),
                "message_update" => {
                    let part = &event["assistantMessageEvent"];
                    let kind = match field(part, "type") {
                        "text_delta" => DeltaKind::Text,
                        "thinking_delta" => DeltaKind::Reasoning,
                        _ => continue,
                    };
                    let delta = field(part, "delta");
                    if kind == DeltaKind::Text {
                        current.push_str(delta);
                    }
                    if !delta.is_empty() {
                        sink.emit(AgentEvent::Delta {
                            kind,
                            delta: delta.to_owned(),
                            tool_id: None,
                            parent_tool_use_id: None,
                        })
                        .await?;
                    }
                }
                "message_end" if event["message"]["role"] == "assistant" => {
                    let message = &event["message"];
                    if message["stopReason"] == "aborted" {
                        return Err(AgentError::Interrupted {
                            reason: "Pi 已中断".into(),
                        });
                    }
                    failed = message["stopReason"] == "error";
                    let complete = content(message);
                    let chunk = if complete.is_empty() {
                        &current
                    } else {
                        &complete
                    };
                    if !chunk.is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(chunk);
                    }
                    current.clear();
                    add_usage(&mut usage, &message["usage"]);
                }
                "tool_execution_start" => {
                    sink.emit(AgentEvent::ToolStarted {
                        tool_id: field(&event, "toolCallId").into(),
                        tool_name: field(&event, "toolName").into(),
                        summary: None,
                        input: Some(event["args"].clone()),
                        parent_tool_use_id: None,
                    })
                    .await?;
                }
                "tool_execution_end" => {
                    sink.emit(AgentEvent::ToolCompleted {
                        tool_id: field(&event, "toolCallId").into(),
                        tool_name: field(&event, "toolName").into(),
                        is_error: event["isError"] == true,
                        output: Some(content(&event["result"])),
                        parent_tool_use_id: None,
                    })
                    .await?;
                }
                "agent_settled" => {
                    if failed {
                        return Err(protocol("Pi 的模型请求失败，请检查主机上的账号和模型配置"));
                    }
                    text.push_str(&current);
                    return Ok(TurnOutcome {
                        native_session_id: req.native_session_id.clone(),
                        final_text: (!text.is_empty()).then_some(text),
                        stop_reason: Some("completed".into()),
                        dispose_after_turn: true,
                        usage: usage.has_data().then_some(usage),
                    });
                }
                _ => {}
            }
        }
    }

    async fn ui(
        &mut self,
        event: &Value,
        turn: Option<&SendTurnRequest>,
    ) -> Result<(), AgentError> {
        let method = field(event, "method");
        if method == "notify" && event["message"] == "pigcode:approval-ready" {
            self.ready = true;
        }
        if !matches!(method, "select" | "confirm" | "input" | "editor") {
            return Ok(());
        }
        let mut reply = json!({"type":"extension_ui_response","id":event["id"]});
        let Some(req) = turn else {
            reply["cancelled"] = json!(true);
            return self.io.send(&reply).await;
        };
        let title = field(event, "title");
        if method == "confirm" {
            let protected = title == "pigcode:tool-call";
            let input = if protected {
                serde_json::from_str(field(event, "message"))
                    .map_err(|_| protocol("Pi 审批信息不完整"))?
            } else {
                Value::Null
            };
            let name = if protected {
                field(&input, "name")
            } else {
                "confirm"
            };
            let args = &input["input"];
            let decision = req
                .interactions
                .request_approval(ApprovalRequest {
                    agent_request_id: event["id"].as_str().map(str::to_owned),
                    payload: ApprovalPayload {
                        tool_name: name.into(),
                        summary: Some(if protected {
                            name.into()
                        } else {
                            format!("{title} · {}", field(event, "message"))
                        }),
                        command: args["command"].as_str().map(str::to_owned),
                        input: protected.then(|| args.clone()),
                        allows_session_grant: false,
                        risk_level: None,
                    },
                    permission_suggestions: None,
                    is_mode_switch: false,
                    forbid_auto_approve: !protected
                        || req.policy.plan_mode
                        || req.policy.enforce_host_approval_hooks,
                })
                .await?;
            reply["confirmed"] = json!(decision.decision != ApprovalDecision::Deny);
        } else {
            let answer = req
                .interactions
                .request_question(QuestionRequest {
                    agent_request_id: event["id"].as_str().map(str::to_owned),
                    questions: vec![QuestionItem {
                        id: "answer".into(),
                        header: None,
                        question: title.to_owned(),
                        multi_select: false,
                        options: event["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str())
                            .map(|v| QuestionOption {
                                label: v.to_owned(),
                                description: None,
                            })
                            .collect(),
                    }],
                })
                .await?;
            if let Some(value) = answer
                .answers
                .first()
                .filter(|_| answer.answered)
                .and_then(|a| a.custom_text.as_ref().or_else(|| a.selected.first()))
            {
                reply["value"] = json!(value);
            } else {
                reply["cancelled"] = json!(true);
            }
        }
        self.io.send(&reply).await
    }
}
fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn content(message: &Value) -> String {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .map(|part| field(part, "text"))
        .collect()
}
fn add_usage(total: &mut TurnUsageStats, info: &Value) {
    let value = |key: &str| info[key].as_u64().unwrap_or_default();
    total.input_tokens = total.input_tokens.saturating_add(value("input"));
    total.output_tokens = total.output_tokens.saturating_add(value("output"));
    total.cached_input_tokens = total.cached_input_tokens.saturating_add(value("cacheRead"));
    total.cache_creation_tokens = total
        .cache_creation_tokens
        .saturating_add(value("cacheWrite"));
    total.last_input_tokens = Some(value("input"));
    total.last_output_tokens = Some(value("output"));
    total.last_cache_read_tokens = Some(value("cacheRead"));
    total.last_cache_creation_tokens = Some(value("cacheWrite"));
    if let Some(cost) = info["cost"]["total"].as_f64() {
        total.cost_usd = Some(total.cost_usd.unwrap_or_default() + cost);
    }
}
