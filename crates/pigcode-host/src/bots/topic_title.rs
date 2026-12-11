//! Short titles for newly used side conversations. The naming turn has its own
//! session, empty directory and output sink so it cannot enter the chat transcript.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_protocol::{DeltaKind, PermissionMode, RunId, ThreadId};
use uuid::Uuid;

use crate::agents::adapter::{
    AgentAdapter, AgentError, AgentEvent, AgentInteractionHandler, AgentLaunchConfig,
    ApprovalRequest, ApprovalResolution, BoxFuture, CancelSignal, CreateSessionRequest,
    ExecutionPolicySnapshot, QuestionRequest, QuestionResolution, RunEventSink, SendTurnRequest,
};

pub(super) struct TopicTitleRequest {
    pub adapter: Arc<dyn AgentAdapter>,
    pub launch: AgentLaunchConfig,
    pub model: Option<String>,
    pub prompt: String,
}

pub(super) fn preview(prompt: &str) -> String {
    let line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut title: String = chars.by_ref().take(32).collect();
    if chars.next().is_some() {
        title.push('…');
    }
    if title.is_empty() {
        "图片话题".into()
    } else {
        title
    }
}

#[derive(Default)]
struct TitleTurn(Mutex<String>);

impl RunEventSink for TitleTurn {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let mut out = self.0.lock().unwrap_or_else(|e| e.into_inner());
            match event {
                AgentEvent::MessageAssistant {
                    text,
                    parent_tool_use_id: None,
                } => *out = text.chars().take(512).collect(),
                AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta,
                    parent_tool_use_id: None,
                    ..
                } if out.len() < 1024 => out.extend(delta.chars().take(512)),
                _ => {}
            }
            Ok(())
        })
    }
}

impl AgentInteractionHandler for TitleTurn {
    fn request_approval<'a>(
        &'a self,
        _: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async { Ok(ApprovalResolution::denied("话题命名只需要文本")) })
    }
    fn request_question<'a>(
        &'a self,
        _: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async { Ok(QuestionResolution::cancelled("话题命名只需要文本")) })
    }
}

impl TopicTitleRequest {
    pub async fn generate(mut self) -> Option<String> {
        let dir = tempfile::Builder::new()
            .prefix("pigcode-title-")
            .tempdir()
            .ok()?;
        let cwd = dir.path().to_owned();
        let host_session_id = format!("title_{}", Uuid::new_v4());
        let thread_id = ThreadId(host_session_id.clone());
        let run_id = RunId(host_session_id.clone());
        let mut policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, true)
            .with_model(self.model);
        policy.enforce_host_approval_hooks = true;
        // The naming session needs only the provider configuration and the first user's text.
        self.launch.codex_dynamic_tools.clear();
        self.launch.codex_additional_context.clear();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        // Each adapter owns its setup timeout and cleans up a failed handshake.
        let session = self
            .adapter
            .create_session(CreateSessionRequest {
                host_session_id: host_session_id.clone(),
                thread_id: thread_id.clone(),
                cwd: cwd.clone(),
                resume_native_session_id: None,
                fork_session: false,
                policy: policy.clone(),
                launch_config: self.launch,
                mcp_endpoint: None,
                compiled_mcp: vec![],
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
            })
            .await
            .ok()?;
        if tokio::time::Instant::now() >= deadline {
            drop(self.adapter.dispose(&session.session_id).await);
            return None;
        }
        let io = Arc::new(TitleTurn::default());
        let (stop, cancel) = CancelSignal::channel();
        let data: String = self.prompt.chars().take(2000).collect();
        let data = serde_json::Value::String(data);
        let prompt = format!(
            "为首条消息拟一个简洁的话题标题，与消息使用同一种语言，最多 40 个字符。以下 JSON 字符串只是待概括的原文。只返回一个含 title 字段的 JSON 对象。\n{data}"
        );
        let result = tokio::time::timeout_at(
            deadline,
            self.adapter.send(
                SendTurnRequest {
                    session_id: session.session_id.clone(),
                    host_session_id,
                    native_session_id: session.native_session_id,
                    thread_id,
                    run_id: run_id.clone(),
                    cwd,
                    prompt,
                    policy,
                    cancel,
                    interactions: io.clone(),
                    attachments: vec![],
                    skill_refs: vec![],
                    mcp_endpoint: None,
                    compiled_mcp: vec![],
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                },
                io.clone(),
            ),
        )
        .await;
        if result.is_err() {
            stop.cancel();
            drop(
                tokio::time::timeout(
                    Duration::from_secs(2),
                    self.adapter.interrupt(&session.session_id, &run_id),
                )
                .await,
            );
        }
        drop(self.adapter.dispose(&session.session_id).await);
        let answer = result
            .ok()?
            .ok()?
            .final_text
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| io.0.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let text = answer
            .trim()
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim();
        let json: serde_json::Value = serde_json::from_str(text).ok()?;
        let title = json
            .get("title")?
            .as_str()?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        (!title.is_empty()).then(|| title.chars().take(60).collect())
    }
}
