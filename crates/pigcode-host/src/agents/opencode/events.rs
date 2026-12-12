//! Versioned wire formats normalized to the common turn event stream.
use super::{
    AgentError, Method, OpenSession, RunEventSink, SendTurnRequest, TurnOutcome, Value, json,
    model, permission_rules, problem, valid_segment,
};
use crate::agents::{AgentEvent, ApprovalRequest, QuestionRequest, TurnUsageStats};
use http_body_util::BodyExt;
use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, DeltaKind, QuestionItem, QuestionOption,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::timeout;

const MAX_FRAME: usize = 16 * 1024 * 1024;
#[derive(Default)]
struct Turn {
    text: String,
    usage: TurnUsageStats,
    user_messages: HashSet<String>,
    part_text: HashMap<String, String>,
    reasoning: HashSet<String>,
    tools: HashMap<String, String>,
    started: HashSet<String>,
    ended: HashSet<String>,
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
fn interrupted() -> AgentError {
    AgentError::Interrupted {
        reason: "OpenCode 运行已中断".into(),
    }
}
fn id_in(value: &Value) -> Result<&str, AgentError> {
    let id = string(value, "id");
    if !valid_segment(id) {
        return Err(problem("OpenCode 事件缺少有效 ID"));
    }
    Ok(id)
}

impl OpenSession {
    fn route(&self, action: &str) -> String {
        if self.service.v2 {
            format!("/api/session/{}/{}", self.id, action)
        } else {
            format!(
                "/session/{}/{}?{}",
                self.id,
                action,
                self.service.location(&self.cwd)
            )
        }
    }

    pub(super) async fn interrupt(&self) -> Result<TurnOutcome, AgentError> {
        let path = self.route(if self.service.v2 {
            "interrupt"
        } else {
            "abort"
        });
        let _result = timeout(
            Duration::from_secs(4),
            self.service.json(Method::POST, &path, None),
        )
        .await;
        Err(interrupted())
    }

    pub(super) async fn prompt(
        &self,
        req: &SendTurnRequest,
        sink: &dyn RunEventSink,
    ) -> Result<TurnOutcome, AgentError> {
        if !req.attachments.is_empty() {
            return Err(AgentError::InvalidConfig {
                message: "此 OpenCode 接入暂不支持附件".into(),
            });
        }
        let previous = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if previous != req.policy {
            if self.service.v2 {
                let path = format!("/api/session/{}", self.id);
                self.service
                    .json(
                        Method::PATCH,
                        &path,
                        Some(json!({"permissions":permission_rules(&req.policy,true)})),
                    )
                    .await?;
                if req.policy.plan_mode != previous.plan_mode {
                    self.service
                        .json(
                            Method::POST,
                            &self.route("agent"),
                            Some(json!({"agent":if req.policy.plan_mode{"plan"}else{"build"}})),
                        )
                        .await?;
                }
                if let Some(selected) = model(&req.policy, true)? {
                    self.service
                        .json(
                            Method::POST,
                            &self.route("model"),
                            Some(json!({"model":selected})),
                        )
                        .await?;
                }
            } else {
                let path = format!("/session/{}?{}", self.id, self.service.location(&self.cwd));
                self.service
                    .json(
                        Method::PATCH,
                        &path,
                        Some(json!({"permission":permission_rules(&req.policy,false)})),
                    )
                    .await?;
            }
            *self
                .policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = req.policy.clone();
        }
        // Subscribe first, otherwise a fast response can finish before we see it.
        let mut body = self.service.events(&self.cwd).await?;
        let (action, input) = if self.service.v2 {
            ("prompt", json!({"text":req.prompt}))
        } else {
            let mut data = json!({"parts":[{"type":"text","text":req.prompt}],"agent":if req.policy.plan_mode{"plan"}else{"build"}});
            if let Some(selection) = model(&req.policy, false)? {
                data["model"] = selection;
            }
            if let Some(effort) = req.policy.effort.as_deref() {
                data["variant"] = json!(effort);
            }
            ("prompt_async", data)
        };
        self.service
            .json(Method::POST, &self.route(action), Some(input))
            .await?;
        let mut turn = Turn::default();
        let mut pending = Vec::new();
        let mut data = Vec::new();
        loop {
            let frame = timeout(Duration::from_secs(120), body.frame())
                .await
                .map_err(|_| AgentError::Timeout {
                    message: "OpenCode 事件流长时间没有响应".into(),
                })?
                .ok_or_else(|| problem("OpenCode 事件流提前结束"))?
                .map_err(|_| problem("OpenCode 事件连接中断"))?;
            let Ok(bytes) = frame.into_data() else {
                continue;
            };
            for slice in bytes.split_inclusive(|b| *b == b'\n') {
                if pending.len() + slice.len() + data.len() > MAX_FRAME {
                    return Err(problem("OpenCode 事件过大"));
                }
                pending.extend_from_slice(slice);
                if pending.last() != Some(&b'\n') {
                    continue;
                }
                let line = pending.strip_suffix(b"\n").unwrap_or(&pending);
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if line.is_empty() && !data.is_empty() {
                    let event: Value = serde_json::from_slice(&data)
                        .map_err(|_| problem("OpenCode 返回了无效事件"))?;
                    data.clear();
                    if self.consume(&event, &mut turn, req, sink).await? {
                        return Ok(TurnOutcome {
                            native_session_id: Some(self.id.clone()),
                            final_text: (!turn.text.is_empty()).then_some(turn.text),
                            stop_reason: Some("completed".into()),
                            dispose_after_turn: false,
                            usage: turn.usage.has_data().then_some(turn.usage),
                        });
                    }
                } else if let Some(payload) = line.strip_prefix(b"data:") {
                    if !data.is_empty() {
                        data.push(b'\n');
                    }
                    data.extend_from_slice(payload.strip_prefix(b" ").unwrap_or(payload));
                }
                pending.clear();
            }
        }
    }

    async fn consume(
        &self,
        event: &Value,
        turn: &mut Turn,
        req: &SendTurnRequest,
        sink: &dyn RunEventSink,
    ) -> Result<bool, AgentError> {
        let kind = string(event, "type");
        let data = if self.service.v2 {
            &event["data"]
        } else {
            &event["properties"]
        };
        let nested = if kind == "form.created" {
            &data["form"]
        } else if kind == "message.updated" {
            &data["info"]
        } else if kind == "message.part.updated" {
            &data["part"]
        } else {
            data
        };
        if data
            .get("sessionID")
            .or_else(|| nested.get("sessionID"))
            .and_then(Value::as_str)
            != Some(self.id.as_str())
        {
            return Ok(false);
        }
        match kind {
            "session.execution.succeeded" | "session.idle" => return Ok(true),
            "session.execution.interrupted" => return Err(interrupted()),
            "session.execution.failed" | "session.error" => {
                return Err(problem(
                    "OpenCode 执行失败，请检查模型、权限和主机上的登录状态",
                ));
            }
            "session.text.delta"
            | "session.reasoning.delta"
            | "session.text.ended"
            | "session.reasoning.ended" => {
                let reasoning = kind.starts_with("session.reasoning.");
                let key = format!(
                    "{}:{}:{reasoning}",
                    string(data, "assistantMessageID"),
                    data["ordinal"]
                );
                turn.text_piece(key, reasoning, kind.ends_with("ended"), data, sink)
                    .await?;
            }
            // session.usage.updated is the cumulative lifetime of a session.
            // Count the final usage for each step of this turn exactly once.
            "session.step.ended" => turn.step(data),
            "session.step.started" => {
                if let (Some(provider), Some(name)) = (
                    data["model"]["providerID"].as_str(),
                    data["model"]["id"].as_str(),
                ) {
                    sink.emit(AgentEvent::ModelObserved {
                        model_id: format!("{provider}/{name}"),
                    })
                    .await?;
                }
            }
            "session.tool.input.started" => {
                turn.tools
                    .insert(id_in(data)?.into(), string(data, "name").to_owned());
            }
            "session.tool.called" | "session.tool.success" | "session.tool.failed" => {
                let key = id_in(data)?.to_owned();
                let name = turn
                    .tools
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| "tool".to_owned());
                turn.tool(
                    sink,
                    key,
                    name,
                    &data["input"],
                    kind != "session.tool.called",
                    kind == "session.tool.failed",
                    data["content"]
                        .as_array()
                        .and_then(|v| v.first())
                        .map(|part| string(part, "text")),
                )
                .await?;
            }
            "permission.asked" => self.approve(req, data).await?,
            "question.asked" | "form.created" => self.question(req, nested).await?,
            "message.updated" => {
                if nested["role"] == "user" {
                    turn.user_messages.insert(string(nested, "id").to_owned());
                } else if nested["error"].is_object() {
                    return Err(problem("OpenCode 模型返回错误"));
                }
            }
            "message.part.updated" | "message.part.delta" => {
                if turn.user_messages.contains(string(nested, "messageID")) {
                    return Ok(false);
                }
                if kind == "message.part.delta" {
                    let key = string(data, "partID").to_owned();
                    let reason = turn.reasoning.contains(&key);
                    if data["field"] == "text" {
                        turn.text_piece(key, reason, false, data, sink).await?;
                    }
                } else {
                    let key = string(nested, "id").to_owned();
                    match string(nested, "type") {
                        "reasoning" | "text" => {
                            let reason = nested["type"] == "reasoning";
                            if reason {
                                turn.reasoning.insert(key.clone());
                            }
                            turn.text_piece(key, reason, true, nested, sink).await?;
                        }
                        "step-finish" => {
                            if turn.ended.insert(key) {
                                turn.step(nested);
                            }
                        }
                        "tool" => {
                            let state = &nested["state"];
                            let status = string(state, "status");
                            if status != "pending" {
                                turn.tool(
                                    sink,
                                    string(nested, "callID").into(),
                                    string(nested, "tool").into(),
                                    &state["input"],
                                    matches!(status, "completed" | "error"),
                                    status == "error",
                                    state["output"].as_str(),
                                )
                                .await?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(false)
    }

    async fn approve(&self, req: &SendTurnRequest, data: &Value) -> Result<(), AgentError> {
        let id = id_in(data)?;
        let name = string(
            data,
            if self.service.v2 {
                "action"
            } else {
                "permission"
            },
        );
        let resources = &data[if self.service.v2 {
            "resources"
        } else {
            "patterns"
        }];
        let summary = resources.as_array().map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        });
        let approval = req
            .interactions
            .request_approval(ApprovalRequest {
                agent_request_id: Some(id.to_owned()),
                payload: ApprovalPayload {
                    tool_name: name.into(),
                    summary,
                    command: data["metadata"]["command"].as_str().map(str::to_owned),
                    input: Some(data["metadata"].clone()),
                    risk_level: None,
                    allows_session_grant: false,
                },
                permission_suggestions: None,
                is_mode_switch: false,
                forbid_auto_approve: req.policy.enforce_host_approval_hooks || req.policy.plan_mode,
            })
            .await?;
        let choice = if approval.decision == ApprovalDecision::Deny {
            "reject"
        } else {
            "once"
        };
        let (path, payload) = if self.service.v2 {
            (
                self.route(&format!("permission/{id}/reply")),
                json!({"decision":choice}),
            )
        } else {
            (
                format!(
                    "/permission/{id}/reply?{}",
                    self.service.location(&self.cwd)
                ),
                json!({"reply":choice}),
            )
        };
        self.service
            .json(Method::POST, &path, Some(payload))
            .await?;
        Ok(())
    }

    async fn question(&self, req: &SendTurnRequest, data: &Value) -> Result<(), AgentError> {
        let id = id_in(data)?;
        let fields = data[if self.service.v2 {
            "fields"
        } else {
            "questions"
        }]
        .as_array()
        .ok_or_else(|| problem("无效的 OpenCode 表单"))?;
        let mut questions = Vec::new();
        let mut can_answer = true;
        for (idx, field) in fields.iter().enumerate() {
            if self.service.v2
                && (!matches!(string(field, "type"), "string" | "multiselect")
                    || field["hidden"] == true
                    || field.get("when").is_some())
            {
                can_answer = false;
                break;
            }
            let header = field["header"]
                .as_str()
                .or_else(|| data["title"].as_str())
                .map(str::to_owned);
            let question = field["question"]
                .as_str()
                .or_else(|| field["title"].as_str())
                .or_else(|| field["description"].as_str())
                .unwrap_or("请选择");
            let options = field["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|opt| {
                    Some(QuestionOption {
                        label: opt["label"].as_str()?.into(),
                        description: opt["description"].as_str().map(str::to_owned),
                    })
                })
                .collect();
            questions.push(QuestionItem {
                id: idx.to_string(),
                header,
                question: question.into(),
                multi_select: field["multiple"] == true || field["type"] == "multiselect",
                options,
            });
        }
        let answer = if can_answer {
            Some(
                req.interactions
                    .request_question(QuestionRequest {
                        agent_request_id: Some(id.into()),
                        questions,
                    })
                    .await?,
            )
        } else {
            None
        };
        let Some(answer) = answer.filter(|a| a.answered) else {
            let (method, url) = if self.service.v2 {
                (Method::DELETE, self.route(&format!("form/{id}")))
            } else {
                (
                    Method::POST,
                    format!("/question/{id}/reject?{}", self.service.location(&self.cwd)),
                )
            };
            self.service.json(method, &url, None).await?;
            return Ok(());
        };
        let mut mapped = serde_json::Map::new();
        let mut lists = Vec::new();
        for (idx, field) in fields.iter().enumerate() {
            let mut values = Vec::new();
            if let Some(result) = answer
                .answers
                .iter()
                .find(|a| a.question_id == idx.to_string())
            {
                for item in &result.selected {
                    let value = field["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|o| o["label"] == item.as_str())
                        .and_then(|o| o["value"].as_str())
                        .unwrap_or(item);
                    values.push(value.to_owned());
                }
                if let Some(custom) = &result.custom_text {
                    values.push(custom.clone());
                }
            }
            if self.service.v2 {
                mapped.insert(
                    string(field, "key").to_owned(),
                    if field["type"] == "multiselect" {
                        json!(values)
                    } else {
                        json!(values.first().cloned().unwrap_or_default())
                    },
                );
            } else {
                lists.push(values)
            }
        }
        let (path, body) = if self.service.v2 {
            (
                self.route(&format!("form/{id}/reply")),
                json!({"answer":mapped}),
            )
        } else {
            (
                format!("/question/{id}/reply?{}", self.service.location(&self.cwd)),
                json!({"answers":lists}),
            )
        };
        self.service.json(Method::POST, &path, Some(body)).await?;
        Ok(())
    }
}

impl Turn {
    fn step(&mut self, data: &Value) {
        let tokens = &data["tokens"];
        let usage = &mut self.usage;
        let input = tokens["input"].as_u64().unwrap_or_default();
        let output = tokens["output"].as_u64().unwrap_or_default();
        let reasoning = tokens["reasoning"].as_u64().unwrap_or_default();
        let read = tokens["cache"]["read"].as_u64().unwrap_or_default();
        let write = tokens["cache"]["write"].as_u64().unwrap_or_default();
        usage.input_tokens = usage.input_tokens.saturating_add(input);
        usage.output_tokens = usage.output_tokens.saturating_add(output);
        usage.reasoning_tokens = usage.reasoning_tokens.saturating_add(reasoning);
        usage.cached_input_tokens = usage.cached_input_tokens.saturating_add(read);
        usage.cache_creation_tokens = usage.cache_creation_tokens.saturating_add(write);
        usage.last_input_tokens = Some(input);
        usage.last_output_tokens = Some(output);
        usage.last_cache_read_tokens = Some(read);
        usage.last_cache_creation_tokens = Some(write);
        usage.last_reasoning_tokens = Some(reasoning);
        if let Some(cost) = data["cost"].as_f64() {
            usage.cost_usd = Some(usage.cost_usd.unwrap_or_default() + cost);
        }
    }

    async fn text_piece(
        &mut self,
        key: String,
        reasoning: bool,
        snapshot: bool,
        payload: &Value,
        sink: &dyn RunEventSink,
    ) -> Result<(), AgentError> {
        let previous = self.part_text.entry(key).or_default();
        let value = if snapshot {
            string(payload, "text")
                .strip_prefix(previous.as_str())
                .unwrap_or_default()
        } else {
            string(payload, "delta")
        };
        if value.is_empty() {
            return Ok(());
        }
        previous.push_str(value);
        if !reasoning {
            self.text.push_str(value);
        }
        sink.emit(AgentEvent::Delta {
            kind: if reasoning {
                DeltaKind::Reasoning
            } else {
                DeltaKind::Text
            },
            delta: value.into(),
            tool_id: None,
            parent_tool_use_id: None,
        })
        .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn tool(
        &mut self,
        sink: &dyn RunEventSink,
        id: String,
        name: String,
        input: &Value,
        finished: bool,
        failed: bool,
        text: Option<&str>,
    ) -> Result<(), AgentError> {
        if self.started.insert(id.clone()) {
            sink.emit(AgentEvent::ToolStarted {
                tool_id: id.clone(),
                tool_name: name.clone(),
                summary: None,
                input: (!input.is_null()).then(|| input.clone()),
                parent_tool_use_id: None,
            })
            .await?;
        }
        if finished && self.ended.insert(id.clone()) {
            sink.emit(AgentEvent::ToolCompleted {
                tool_id: id,
                tool_name: name,
                is_error: failed,
                output: text.map(str::to_owned),
                parent_tool_use_id: None,
            })
            .await?;
        }
        Ok(())
    }
}
