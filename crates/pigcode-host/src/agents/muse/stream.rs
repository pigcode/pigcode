use super::*;
use crate::agents::{AgentEvent, ApprovalRequest, QuestionRequest, TurnUsageStats};
use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, DeltaKind, QuestionItem, QuestionOption,
};
use std::collections::HashMap;
use std::collections::HashSet;

fn record_usage(total: &mut TurnUsageStats, data: &Value) {
    let usage = &data["usage"];
    let value = |key: &str| usage[key].as_u64().unwrap_or_default();
    let input = value("inputTokens");
    let read = value("cacheReadTokens").max(value("cachedTokens"));
    let write = value("cacheWriteTokens");
    let output = value("outputTokens");
    let reasoning = value("reasoningTokens");
    total.input_tokens = total.input_tokens.saturating_add(input);
    total.cached_input_tokens = total.cached_input_tokens.saturating_add(read);
    total.cache_creation_tokens = total.cache_creation_tokens.saturating_add(write);
    total.output_tokens = total.output_tokens.saturating_add(output);
    total.reasoning_tokens = total.reasoning_tokens.saturating_add(reasoning);

    // A turn can contain multiple model calls. Only the most recent request
    // occupies the context window, including when promptTokens is omitted.
    if usage["inputTokens"].is_u64() || read > 0 || write > 0 {
        total.last_input_tokens = Some(input);
        total.last_cache_read_tokens = Some(read);
        total.last_cache_creation_tokens = Some(write);
        total.context_used_tokens = data["promptTokens"].as_u64();
    } else if let Some(prompt) = data["promptTokens"].as_u64() {
        total.context_used_tokens = Some(prompt);
    }
    total.last_output_tokens = Some(output);
    total.last_reasoning_tokens = Some(reasoning);
}

impl Msp {
    pub(super) async fn cancel(&mut self) -> Result<TurnOutcome, AgentError> {
        let _result = timeout(
            Duration::from_secs(3),
            self.call("turn/interrupt", json!({})),
        )
        .await;
        Err(AgentError::Interrupted {
            reason: "Muse Code 运行已中断".into(),
        })
    }

    pub(super) async fn prompt(
        &mut self,
        req: &SendTurnRequest,
        sink: &dyn RunEventSink,
    ) -> Result<TurnOutcome, AgentError> {
        if !req.attachments.is_empty() {
            return Err(AgentError::InvalidConfig {
                message: "当前 Muse 接入不支持图片附件".into(),
            });
        }
        let mut params = json!({"input":[{"type":"text","text":req.prompt}],"displayText":req.prompt,"workspaceRoots":[self.workspace]});
        if let Some(effort) = req
            .policy
            .effort
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "default")
        {
            params["reasoningEffort"] = json!(effort);
        }
        let started = self.call("turn/start", params).await?;
        let turn = text(&started, "turnId");
        if turn.is_empty() || started["startedNewTurn"] != true {
            return Err(protocol("Muse 未启动新一轮会话"));
        }
        let mut result = String::new();
        let mut active = HashMap::<String, String>::new();
        let mut streamed = HashMap::<String, String>::new();
        let mut completed = HashSet::new();
        let mut answered = HashSet::new();
        let mut usage = TurnUsageStats::default();
        loop {
            let event = if let Some(queued) = self.pending.pop_front() {
                queued
            } else {
                self.read().await?
            };
            let method = text(&event, "method");
            let data = &event["params"];
            if text(data, "sessionId") != self.id
                || data["turnId"].as_str().is_some_and(|id| id != turn)
            {
                continue;
            }
            match method {
                "item/started" | "item/updated" | "item/completed" => {
                    let item = &data["item"];
                    if item["turnId"].as_str().is_some_and(|id| id != turn) {
                        continue;
                    }
                    let id = text(item, "itemId");
                    let kind = text(item, "kind");
                    let is_new = active.insert(id.into(), kind.into()).is_none();
                    if kind == "toolCall" && is_new {
                        sink.emit(AgentEvent::ToolStarted {
                            tool_id: id.into(),
                            tool_name: text(item, "tool").into(),
                            summary: item["commandText"].as_str().map(str::to_owned),
                            input: serde_json::from_str(text(item, "args")).ok(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    }
                    if method != "item/completed" || !completed.insert(id.to_owned()) {
                        continue;
                    }
                    match kind {
                        "agentMessage" => {
                            let delivered = streamed.get(id).map_or("", String::as_str);
                            let message = item["text"].as_str().unwrap_or(delivered);
                            if !result.is_empty() {
                                result.push('\n');
                            }
                            result.push_str(message);
                            if let Some(suffix) =
                                message.strip_prefix(delivered).filter(|x| !x.is_empty())
                            {
                                sink.emit(AgentEvent::Delta {
                                    kind: DeltaKind::Text,
                                    delta: suffix.to_owned(),
                                    tool_id: None,
                                    parent_tool_use_id: None,
                                })
                                .await?;
                            }
                        }
                        "toolCall" => {
                            sink.emit(AgentEvent::ToolCompleted {
                                tool_id: id.into(),
                                tool_name: text(item, "tool").into(),
                                is_error: item["status"] == "failed"
                                    || item["failureReason"].is_string(),
                                output: item["visibleOutput"]
                                    .as_str()
                                    .or_else(|| item["failureReason"].as_str())
                                    .map(str::to_owned),
                                parent_tool_use_id: None,
                            })
                            .await?;
                        }
                        _ => {}
                    }
                }
                "item/delta" => {
                    let id = text(data, "itemId");
                    let kind = match active.get(id).map(String::as_str) {
                        Some("agentMessage")
                            if data["field"].as_str().is_none_or(|f| f == "text") =>
                        {
                            DeltaKind::Text
                        }
                        Some("reasoning") => DeltaKind::Reasoning,
                        _ => continue,
                    };
                    let delta = text(data, "delta");
                    if kind == DeltaKind::Text {
                        streamed.entry(id.into()).or_default().push_str(delta);
                    }
                    sink.emit(AgentEvent::Delta {
                        kind,
                        delta: delta.into(),
                        tool_id: None,
                        parent_tool_use_id: None,
                    })
                    .await?;
                }
                "session/tokenUsage" => record_usage(&mut usage, data),
                "approval/requested" | "approval/updated" => {
                    if answered.insert(data["currentRequirementId"].to_string()) {
                        self.approve(data, req).await?;
                    }
                }
                "userInput/requested" => self.ask(data, req).await?,
                "turn/completed" => {
                    return match text(data, "terminal") {
                        "completed" => Ok(TurnOutcome {
                            native_session_id: Some(self.id.clone()),
                            final_text: (!result.is_empty()).then_some(result),
                            stop_reason: Some("completed".into()),
                            dispose_after_turn: true,
                            usage: usage.has_data().then_some(usage),
                        }),
                        "cancelled" => Err(AgentError::Interrupted {
                            reason: "Muse Code 已中断".into(),
                        }),
                        _ => Err(protocol("Muse Code 运行失败，请检查登录状态和模型权限")),
                    };
                }
                _ => {}
            }
        }
    }

    async fn approve(&mut self, data: &Value, req: &SendTurnRequest) -> Result<(), AgentError> {
        let id = text(data, "approvalId");
        let input: Option<Value> = serde_json::from_str(text(data, "rawArgs")).ok();
        let answer = req
            .interactions
            .request_approval(ApprovalRequest {
                agent_request_id: Some(id.to_owned()),
                permission_suggestions: None,
                is_mode_switch: false,
                forbid_auto_approve: data["protectedWrite"] == true
                    || data["judgeEscalated"] == true
                    || req.policy.enforce_host_approval_hooks,
                payload: ApprovalPayload {
                    tool_name: text(data, "toolName").into(),
                    summary: data["subject"]["summary"].as_str().map(str::to_owned),
                    command: input
                        .as_ref()
                        .and_then(|v| v["command"].as_str())
                        .map(str::to_owned),
                    input,
                    risk_level: None,
                    allows_session_grant: false,
                },
            })
            .await?;
        let choices = data["availableChoices"]
            .as_array()
            .ok_or_else(|| protocol("Muse 未返回可用审批选项"))?;
        let pick = |decision: &str| {
            choices
                .iter()
                .find(|choice| choice["decision"] == decision && choice["scope"] == "once")
                .and_then(|choice| choice["choiceId"].as_str())
        };
        let selected = if answer.decision == ApprovalDecision::Deny {
            pick("denied").or_else(|| pick("abort"))
        } else {
            pick("approved")
        };
        let choice_id = selected.ok_or_else(|| protocol("Muse 未提供对应的一次性审批选项"))?;
        self.call("approval/decide",json!({"approvalId":id,"requirementId":data["currentRequirementId"],"choiceId":choice_id})).await?;
        Ok(())
    }

    async fn ask(&mut self, data: &Value, req: &SendTurnRequest) -> Result<(), AgentError> {
        let id = text(data, "userInputId");
        let questions = data["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|q| QuestionItem {
                id: text(q, "id").into(),
                question: text(q, "question").into(),
                header: q["header"].as_str().map(str::to_owned),
                multi_select: q["selection"]["mode"] == "multiple",
                options: q["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| QuestionOption {
                        label: text(v, "label").into(),
                        description: v["description"].as_str().map(str::to_owned),
                    })
                    .collect(),
            })
            .collect();
        let reply = req
            .interactions
            .request_question(QuestionRequest {
                agent_request_id: Some(id.into()),
                questions,
            })
            .await?;
        if reply.answered {
            let answers: Vec<_> = reply
                .answers
                .iter()
                .map(|a| {
                    let mut answer = json!({"questionId":a.question_id});
                    if a.selected.len() == 1 {
                        answer["selectedLabel"] = json!(a.selected[0]);
                    } else if !a.selected.is_empty() {
                        answer["selectedLabels"] = json!(a.selected);
                    }
                    if let Some(value) = &a.custom_text {
                        answer["freeText"] = json!(value);
                    }
                    answer
                })
                .collect();
            self.call(
                "userInput/answer",
                json!({"userInputId":id,"answers":answers}),
            )
            .await?;
        } else {
            self.call("userInput/cancel", json!({"userInputId":id}))
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_repeated_usage_preserves_turn_totals_but_only_last_context() {
        let mut stats = TurnUsageStats::default();
        record_usage(
            &mut stats,
            &json!({"promptTokens": 110, "usage":{
                "inputTokens":30, "cachedTokens":70, "cacheWriteTokens":2, "outputTokens":9
            }}),
        );
        assert_eq!(stats.effective_context_used(), 110);
        record_usage(
            &mut stats,
            &json!({"usage":{
                "inputTokens":7, "cacheReadTokens":20, "cacheWriteTokens":3, "outputTokens":5,
                "reasoningTokens":1
            }}),
        );
        assert_eq!(stats.effective_context_used(), 30);
        assert_eq!(stats.last_output_tokens, Some(5));
        assert_eq!(stats.last_reasoning_tokens, Some(1));
        assert_eq!(stats.input_tokens, 37);
        assert_eq!(stats.cached_input_tokens, 90);
        assert_eq!(stats.cache_creation_tokens, 5);
        assert_eq!(stats.output_tokens, 14);
    }
}
