//! End-to-end integration tests for [`ClaudeAdapter`] (M1-10 / D5 Route A), exercising a
//! cross-platform zero-dependency compiled mock `claude` CLI subprocess across streaming,
//! `lastText` deduplication, `parent_tool_use_id` subagent grouping, 3 tool approval decisions
//! (with `updatedPermissions`), `AskUserQuestion` (`updatedInput.answers`), `ExitPlanMode`
//! (`setMode` + `PolicyModeChanged`), graceful `interrupt` + 3s process-tree force kill,
//! unknown-event tolerance, `initialize` model discovery + `CLAUDE_FALLBACK_MODELS`,
//! `is_session_not_found` handoff, `--mcp-config`, and the `tests/fixtures/claude_2_1/*.ndjson`
//! auto-scan regression hook for M1-15.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use pigcode_host::agents::claude::{
    CLAUDE_ADAPTER_ID, CLAUDE_DISPLAY_NAME, CLAUDE_FALLBACK_MODELS, ClaudeAdapter,
    ClaudeWireMessage, DEFAULT_INTERRUPT_GRACE, InboundControlRequestPayload, NormalizedAction,
    StreamNormalizer, build_ask_user_question_updated_input, build_can_use_tool_allow_response,
    build_can_use_tool_deny_response, build_exit_plan_mode_permissions, fallback_models,
    parse_ask_user_question_items, parse_wire_message,
};
use pigcode_host::agents::{
    AGENT_FEATURE_FLAG_COUNT, AgentAdapter, AgentError, AgentEvent, AgentInteractionHandler,
    AgentLaunchConfig, AgentRegistry, ApprovalBridge, ApprovalRequest, ApprovalResolution,
    BoxFuture, CancelSignal, CreateSessionRequest, ExecutionPolicySnapshot, MCP_SERVER_NAME,
    McpBridge, ProcessTreeRegistry, QuestionRequest, QuestionResolution, RunEventSink,
    RunScheduler, SchedulerConfig, SendTurnRequest, StartRunRequest, query_process_start_time,
    start_time_matches,
};
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::storage::{
    ItemAttribution, NewAgentSession, NewProject, NewThread, StorageHandle,
};
use pigcode_protocol::{
    ApprovalDecision, DeltaKind, HostEvent, HostId, PermissionMode, PlanStepStatus, QuestionAnswer,
    RunId, RunStatus, ThreadId,
};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::broadcast;

/// Pure-`std` Rust source for the cross-platform mock `claude` CLI executable compiled once per
/// test binary via `rustc`. Zero network access, zero external crates, works on macOS/Linux/Windows.
const MOCK_CLAUDE_CLI_SRC: &str = r##"
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::process::{self, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn capture_line(capture_path: Option<&str>, line: &str) {
    if let Some(path) = capture_path {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }
}

fn emit(line: &str) {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let _ = writeln!(handle, "{line}");
    let _ = handle.flush();
}

fn extract_json_str(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = line.find(&needle)? + needle.len();
    let rest = line[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn format_args_json(args: &[String]) -> String {
    let items: Vec<String> = args
        .iter()
        .map(|a| format!("\"{}\"", escape_json(a)))
        .collect();
    format!("[{}]", items.join(","))
}

fn read_stdin_line(reader: &mut io::BufReader<io::Stdin>, capture_path: Option<&str>) -> Option<String> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            let trimmed = line.trim().to_owned();
            capture_line(capture_path, &format!("STDIN:{trimmed}"));
            Some(trimmed)
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();

    // Helper mode: long-lived grandchild used to verify process-tree termination.
    if args.len() >= 2 && args[0] == "--grandchild-sleep" {
        let pid_file = &args[1];
        let _ = fs::write(pid_file, process::id().to_string());
        thread::sleep(Duration::from_secs(60));
        return;
    }

    let capture_path = env::var("MOCK_CLAUDE_CAPTURE_FILE").ok();
    let capture_ref = capture_path.as_deref();
    capture_line(capture_ref, &format!("ARGV:{}", format_args_json(&args)));
    for (flag, tag) in [("--mcp-config", "MCP_CONFIG"), ("--settings", "SETTINGS")] {
        if let Some(idx) = args.iter().position(|a| a == flag) {
            if let Some(path_arg) = args.get(idx + 1) {
                if let Ok(raw) = fs::read_to_string(path_arg) {
                    let compact = raw.replace('\r', "").replace('\n', "");
                    capture_line(capture_ref, &format!("{tag}_JSON:{compact}"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(meta) = fs::metadata(path_arg) {
                        capture_line(
                            capture_ref,
                            &format!("{tag}_MODE:{:o}", meta.permissions().mode() & 0o777),
                        );
                    }
                }
            }
        }
    }
    match env::var("ANTHROPIC_API_KEY") {
        Ok(val) => capture_line(capture_ref, &format!("API_KEY:SET:{val}")),
        Err(_) => capture_line(capture_ref, "API_KEY:UNSET"),
    }

    if args.iter().any(|a| a == "--version") {
        let mode = env::var("MOCK_CLAUDE_VERSION_MODE").unwrap_or_default();
        if mode == "hang" {
            thread::sleep(Duration::from_secs(30));
            return;
        }
        if mode == "fail" {
            eprintln!("broken claude binary");
            process::exit(2);
        }
        emit("2.1.332 (Claude Code)");
        return;
    }

    if args.len() >= 2 && args[0] == "auth" && args[1] == "status" {
        let mode = env::var("MOCK_CLAUDE_AUTH_MODE").unwrap_or_else(|_| "logged_in".to_owned());
        match mode.as_str() {
            "logged_in" => {
                emit(r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","email":"alice@example.com"}"#);
                return;
            }
            "logged_out_nonzero" => {
                emit(r#"{"loggedIn":false,"authMethod":"none"}"#);
                process::exit(1);
            }
            "unsupported_json_error" => {
                emit(r#"{"error":"unsupported"}"#);
                process::exit(1);
            }
            "hang" => {
                thread::sleep(Duration::from_secs(30));
                return;
            }
            _ => {
                emit(r#"{"loggedIn":true,"authMethod":"api_key"}"#);
                return;
            }
        }
    }

    let scenario = env::var("MOCK_CLAUDE_SCENARIO").unwrap_or_else(|_| "streaming_and_subagent".to_owned());
    let mut reader = io::BufReader::new(io::stdin());

    match scenario.as_str() {
        "initialize_ok" => {
            if let Some(line) = read_stdin_line(&mut reader, capture_ref) {
                let req_id = extract_json_str(&line, "request_id").unwrap_or_else(|| "unknown".to_owned());
                emit(&format!(
                    r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{req_id}","response":{{"models":[{{"value":"default","displayName":"Default (2.1)"}},{{"value":"claude-sonnet-4-5","displayName":"Claude Sonnet 4.5","contextWindow":200000}},{{"value":"claude-opus-4-1","displayName":"Claude Opus 4.1","contextWindow":200000}}],"commands":[{{"name":"compact","description":"Compact thread","argumentHint":"[focus]"}},{{"name":"/review","description":"Review changes"}}]}}}}}}"#
                ));
            }
        }
        "initialize_noisy_stderr" => {
            let chunk = "stderr-diagnostic-padding-0123456789abcdef\n";
            let stderr = io::stderr();
            let mut err_handle = stderr.lock();
            for _ in 0..4096 {
                let _ = err_handle.write_all(chunk.as_bytes());
            }
            let _ = err_handle.flush();
            if let Some(line) = read_stdin_line(&mut reader, capture_ref) {
                let req_id = extract_json_str(&line, "request_id").unwrap_or_else(|| "unknown".to_owned());
                emit(&format!(
                    r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{req_id}","response":{{"models":[{{"value":"claude-sonnet-4-5","displayName":"Noisy Sonnet"}}]}}}}}}"#
                ));
            }
        }
        "initialize_error" => {
            if let Some(line) = read_stdin_line(&mut reader, capture_ref) {
                let req_id = extract_json_str(&line, "request_id").unwrap_or_else(|| "unknown".to_owned());
                emit(&format!(
                    r#"{{"type":"control_response","response":{{"subtype":"error","request_id":"{req_id}","error":"initialize unsupported"}}}}"#
                ));
            }
        }
        "initialize_exit_empty" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            process::exit(1);
        }
        "streaming_and_subagent" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-stream-1","model":"claude-sonnet-4-5"}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Planning steps..."}}}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":null,"event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_bash_1","name":"Bash"}}}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"cargo check\"}"}}}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":null,"event":{"type":"content_block_stop","index":1}}"#);
            emit(r#"{"type":"assistant","session_id":"sess-stream-1","parent_tool_use_id":null,"message":{"id":"msg_1","content":[{"type":"thinking","thinking":"Planning steps..."},{"type":"tool_use","id":"toolu_bash_1","name":"Bash","input":{"command":"cargo check"}},{"type":"tool_use","id":"toolu_todo_1","name":"TodoWrite","input":{"todos":[{"id":"1","content":"Inspect workspace","status":"completed"},{"id":"2","content":"Run tests","status":"in_progress"}]}},{"type":"tool_use","id":"toolu_sub_1","name":"Task","input":{"description":"Explore crate","prompt":"Inspect crates/pigcode-host"}}]}}"#);
            emit(r#"{"type":"user","session_id":"sess-stream-1","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_bash_1","content":"Finished dev profile","is_error":false}]}}"#);
            // Nested subagent events carrying `parent_tool_use_id: "toolu_sub_1"`
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":"toolu_sub_1","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Subagent finding"}}}"#);
            emit(r#"{"type":"assistant","session_id":"sess-stream-1","parent_tool_use_id":"toolu_sub_1","message":{"id":"msg_sub_1","content":[{"type":"tool_use","id":"toolu_read_sub","name":"Read","input":{"file_path":"src/lib.rs"}},{"type":"text","text":"Subagent finding"}]}}"#);
            emit(r#"{"type":"user","session_id":"sess-stream-1","parent_tool_use_id":"toolu_sub_1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_read_sub","content":"pub mod agents;","is_error":false}]}}"#);
            emit(r#"{"type":"user","session_id":"sess-stream-1","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_sub_1","content":"Subagent complete","is_error":false}]}}"#);
            // Root streaming text + duplicate assistant snapshots + result repeating lastText
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello "}}}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-stream-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Pigcode!"}}}"#);
            emit(r#"{"type":"assistant","session_id":"sess-stream-1","parent_tool_use_id":null,"message":{"id":"msg_2","content":[{"type":"text","text":"Hello Pigcode!"}]}}"#);
            emit(r#"{"type":"assistant","session_id":"sess-stream-1","parent_tool_use_id":null,"message":{"id":"msg_2","content":[{"type":"text","text":"Hello Pigcode!"}]}}"#);
            emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"Hello Pigcode!","session_id":"sess-stream-1","stop_reason":"end_turn"}"#);
        }
        "approvals_three_decisions" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-appr-1","model":"claude-sonnet-4-5"}"#);

            // 1. Allow-once request
            emit(r#"{"type":"control_request","request_id":"req_once","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo once"},"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"echo:*"}],"behavior":"allow","destination":"session"}],"decision_reason":"Run shell echo"}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);

            // 2. Allow-for-session request (must echo updatedPermissions!)
            emit(r#"{"type":"control_request","request_id":"req_sess","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"src/main.rs","old_string":"a","new_string":"b"},"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Edit"}],"behavior":"allow","destination":"session"}]}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);

            // 3. Deny request
            emit(r#"{"type":"control_request","request_id":"req_deny","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf /tmp/danger"}}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);

            // 4. Built-in read-only `thread_read` MCP tool (auto-approved by ApprovalBridge)
            emit(r#"{"type":"control_request","request_id":"req_auto","request":{"subtype":"can_use_tool","tool_name":"mcp__pigcode-mcp-bridge__thread_read","input":{"threadId":"thr_1"}}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);

            emit(r#"{"type":"assistant","session_id":"sess-appr-1","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"All approval paths settled."}]}}"#);
            emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"All approval paths settled.","session_id":"sess-appr-1"}"#);
        }
        "ask_user_question" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-ask-1","model":"claude-sonnet-4-5"}"#);
            emit(r#"{"type":"control_request","request_id":"req_ask_1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"header":"Lang","question":"Preferred language?","multiSelect":false,"options":[{"label":"Rust","description":"Memory safe"},{"label":"Go","description":"Fast compile"}]},{"header":"Caps","question":"Enabled capabilities?","multiSelect":true,"options":[{"label":"Streaming"},{"label":"Approvals"}]}]}}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"assistant","session_id":"sess-ask-1","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Received answers."}]}}"#);
            emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"Received answers.","session_id":"sess-ask-1"}"#);
        }
        "exit_plan_mode" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-plan-1","model":"claude-sonnet-4-5"}"#);
            emit(r#"{"type":"control_request","request_id":"req_plan_1","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"1. Refactor module\n2. Run cargo test"}}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"assistant","session_id":"sess-plan-1","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Plan transition handled."}]}}"#);
            emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"Plan transition handled.","session_id":"sess-plan-1"}"#);
        }
        "graceful_interrupt" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-int-1","model":"claude-sonnet-4-5"}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-int-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Working..."}}}"#);
            while let Some(line) = read_stdin_line(&mut reader, capture_ref) {
                if line.contains("\"interrupt\"") {
                    let req_id = extract_json_str(&line, "request_id").unwrap_or_else(|| "int".to_owned());
                    emit(&format!(
                        r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{req_id}","response":{{}}}}}}"#
                    ));
                    emit(r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"Interrupted by user","session_id":"sess-int-1"}"#);
                    break;
                }
            }
        }
        "hang_interrupt_with_grandchild" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            if let Ok(pid_file) = env::var("MOCK_CLAUDE_GRANDCHILD_PID_FILE") {
                if let Ok(exe) = env::current_exe() {
                    let _ = Command::new(exe)
                        .args(["--grandchild-sleep", &pid_file])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                    let start = Instant::now();
                    while start.elapsed() < Duration::from_secs(3) {
                        if fs::metadata(&pid_file).is_ok_and(|m| m.len() > 0) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-hang-1","model":"claude-sonnet-4-5"}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-hang-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Stuck..."}}}"#);
            // Read and record stdin lines, deliberately ignoring interrupt so host hits 3s timeout!
            while let Some(_line) = read_stdin_line(&mut reader, capture_ref) {
                thread::sleep(Duration::from_secs(60));
            }
            thread::sleep(Duration::from_secs(60));
        }
        "unknown_events" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit("non-json diagnostic preamble line");
            emit(r#"{"type":"system","subtype":"init","session_id":"sess-unk-1","model":"claude-sonnet-4-5"}"#);
            emit(r#"{"type":"system","subtype":"future_status_v9","detail":{"nested":true}}"#);
            emit(r#"{"type":"rate_limit_event","retry_after_ms":250}"#);
            emit(r#"{"type":"stream_event","session_id":"sess-unk-1","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"future_delta_kind","blob":"xyz"}}}"#);
            emit(r#"{"type":"assistant","session_id":"sess-unk-1","parent_tool_use_id":null,"message":{"content":[{"type":"future_block_kind","data":42},{"type":"text","text":"Survived unknown frames."}]}}"#);
            emit(r#"{"type":"control_request","request_id":"unk_ctrl_1","request":{"subtype":"future_control_subtype","payload":{}}}"#);
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"Survived unknown frames.","session_id":"sess-unk-1"}"#);
        }
        "session_not_found_result" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            let has_resume = args.iter().any(|a| a == "--resume");
            if has_resume {
                emit(r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: stale-sess-404"]}"#);
            } else {
                emit(r#"{"type":"system","subtype":"init","session_id":"sess-fresh-recovered","model":"claude-sonnet-4-5"}"#);
                emit(r#"{"type":"assistant","session_id":"sess-fresh-recovered","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Recovered in fresh session."}]}}"#);
                emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"Recovered in fresh session.","session_id":"sess-fresh-recovered"}"#);
            }
        }
        "session_not_found_stderr" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            eprintln!("Error: No conversation found with session ID: gone-stderr-404");
            process::exit(1);
        }
        "multi_turn" => {
            let mut turn = 0u32;
            while let Some(_line) = read_stdin_line(&mut reader, capture_ref) {
                turn += 1;
                if turn == 1 {
                    emit(r#"{"type":"system","subtype":"init","session_id":"sess-multi-1","model":"claude-sonnet-4-5"}"#);
                }
                emit(&format!(
                    r#"{{"type":"assistant","session_id":"sess-multi-1","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"Turn {turn} ok"}}]}}}}"#
                ));
                emit(&format!(
                    r#"{{"type":"result","subtype":"success","is_error":false,"result":"Turn {turn} ok","session_id":"sess-multi-1"}}"#
                ));
            }
        }
        "exit_plan_then_multi_turn" => {
            let mut turn = 0u32;
            while let Some(_line) = read_stdin_line(&mut reader, capture_ref) {
                turn += 1;
                if turn == 1 {
                    emit(r#"{"type":"system","subtype":"init","session_id":"sess-plan-multi","model":"claude-sonnet-4-5"}"#);
                    emit(r#"{"type":"control_request","request_id":"req_plan_multi","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"Execute plan"}}}"#);
                    let _ = read_stdin_line(&mut reader, capture_ref);
                }
                emit(&format!(
                    r#"{{"type":"assistant","session_id":"sess-plan-multi","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"Plan multi turn {turn}"}}]}}}}"#
                ));
                emit(&format!(
                    r#"{{"type":"result","subtype":"success","is_error":false,"result":"Plan multi turn {turn}","session_id":"sess-plan-multi"}}"#
                ));
            }
        }
        "fork_once_single_turn" => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            let sid = "sess-forked-1";
            emit(&format!(
                r#"{{"type":"system","subtype":"init","session_id":"{sid}","model":"claude-sonnet-4-5"}}"#
            ));
            emit(&format!(
                r#"{{"type":"assistant","session_id":"{sid}","parent_tool_use_id":null,"message":{{"content":[{{"type":"text","text":"Fork turn ok"}}]}}}}"#
            ));
            emit(&format!(
                r#"{{"type":"result","subtype":"success","is_error":false,"result":"Fork turn ok","session_id":"{sid}"}}"#
            ));
        }
        _ => {
            let _ = read_stdin_line(&mut reader, capture_ref);
            emit(r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"sess-default"}"#);
        }
    }
}
"##;

/// Compiles the mock `claude` CLI once per test run using `rustc` and caches its binary path.
fn mock_claude_binary() -> PathBuf {
    static BIN_PATH: OnceLock<PathBuf> = OnceLock::new();
    BIN_PATH
        .get_or_init(|| {
            let base_dir = option_env!("CARGO_TARGET_TMPDIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(format!("pigcode-mock-claude-{}", std::process::id()));
            fs::create_dir_all(&base_dir).expect("create mock claude build dir");

            let src_path = base_dir.join("mock_claude.rs");
            let bin_name = if cfg!(windows) {
                "mock-claude.exe"
            } else {
                "mock-claude"
            };
            let bin_path = base_dir.join(bin_name);
            fs::write(&src_path, MOCK_CLAUDE_CLI_SRC).expect("write mock claude source");

            let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
            let output = Command::new(rustc)
                .args(["--edition=2024", "-C", "opt-level=0", "-o"])
                .arg(&bin_path)
                .arg(&src_path)
                .output()
                .expect("spawn rustc for mock claude binary");
            assert!(
                output.status.success(),
                "failed to compile mock claude CLI:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            bin_path
        })
        .clone()
}

struct CapturedRun {
    argv: Vec<String>,
    argvs: Vec<Vec<String>>,
    api_key: Option<String>,
    stdin_messages: Vec<Value>,
    mcp_config_jsons: Vec<Value>,
    #[cfg(unix)]
    mcp_config_modes: Vec<String>,
    settings_jsons: Vec<Value>,
    #[cfg(unix)]
    settings_modes: Vec<String>,
}

fn read_capture(path: &Path) -> CapturedRun {
    let raw = fs::read_to_string(path).expect("read mock claude capture file");
    let mut argv = Vec::new();
    let mut argvs = Vec::new();
    let mut api_key = None;
    let mut stdin_messages = Vec::new();
    let mut mcp_config_jsons = Vec::new();
    #[cfg(unix)]
    let mut mcp_config_modes = Vec::new();
    let mut settings_jsons = Vec::new();
    #[cfg(unix)]
    let mut settings_modes = Vec::new();

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("ARGV:") {
            let parsed: Vec<String> = serde_json::from_str(rest).expect("parse captured ARGV JSON");
            argv = parsed.clone();
            argvs.push(parsed);
        } else if let Some(rest) = line.strip_prefix("API_KEY:SET:") {
            api_key = Some(rest.to_owned());
        } else if line == "API_KEY:UNSET" {
            api_key = None;
        } else if let Some(rest) = line.strip_prefix("MCP_CONFIG_JSON:") {
            let parsed: Value = serde_json::from_str(rest).expect("parse captured MCP_CONFIG JSON");
            mcp_config_jsons.push(parsed);
        } else if let Some(rest) = line.strip_prefix("MCP_CONFIG_MODE:") {
            #[cfg(unix)]
            mcp_config_modes.push(rest.to_owned());
            #[cfg(not(unix))]
            let _ = rest;
        } else if let Some(rest) = line.strip_prefix("SETTINGS_JSON:") {
            let parsed: Value = serde_json::from_str(rest).expect("parse captured SETTINGS JSON");
            settings_jsons.push(parsed);
        } else if let Some(rest) = line.strip_prefix("SETTINGS_MODE:") {
            #[cfg(unix)]
            settings_modes.push(rest.to_owned());
            #[cfg(not(unix))]
            let _ = rest;
        } else if let Some(rest) = line.strip_prefix("STDIN:")
            && !rest.trim().is_empty()
        {
            let parsed: Value = serde_json::from_str(rest).expect("parse captured STDIN JSON");
            stdin_messages.push(parsed);
        }
    }

    CapturedRun {
        argv,
        argvs,
        api_key,
        stdin_messages,
        mcp_config_jsons,
        #[cfg(unix)]
        mcp_config_modes,
        settings_jsons,
        #[cfg(unix)]
        settings_modes,
    }
}

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<AgentEvent>>,
}

impl RecordingSink {
    fn snapshot(&self) -> Vec<AgentEvent> {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl RunEventSink for RecordingSink {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            self.events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
            Ok(())
        })
    }
}

struct DenyAllInteractions;

impl AgentInteractionHandler for DenyAllInteractions {
    fn request_approval<'a>(
        &'a self,
        _request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async move { Ok(ApprovalResolution::denied("unexpected approval")) })
    }

    fn request_question<'a>(
        &'a self,
        _request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async move { Ok(QuestionResolution::cancelled("unexpected question")) })
    }
}

struct ScriptedInteractions {
    on_approval: Arc<dyn Fn(ApprovalRequest) -> ApprovalResolution + Send + Sync>,
    on_question: Arc<dyn Fn(QuestionRequest) -> QuestionResolution + Send + Sync>,
}

impl AgentInteractionHandler for ScriptedInteractions {
    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async move { Ok((self.on_approval)(request)) })
    }

    fn request_question<'a>(
        &'a self,
        request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async move { Ok((self.on_question)(request)) })
    }
}

fn mock_launch_config(
    scenario: &str,
    capture_file: &Path,
    profile_dir: Option<PathBuf>,
) -> AgentLaunchConfig {
    let mut env = BTreeMap::new();
    env.insert("MOCK_CLAUDE_SCENARIO".to_owned(), scenario.to_owned());
    env.insert(
        "MOCK_CLAUDE_CAPTURE_FILE".to_owned(),
        capture_file.to_string_lossy().into_owned(),
    );
    AgentLaunchConfig {
        binary_path: Some(mock_claude_binary()),
        env,
        profile_dir,
        ..AgentLaunchConfig::default()
    }
}

async fn setup_test_storage_and_bridge() -> (
    TempDir,
    StorageHandle,
    ApprovalBridge,
    broadcast::Sender<HostEvent>,
    ThreadId,
    RunId,
) {
    let tmp = TempDir::new().expect("tempdir");
    let storage = StorageHandle::open(tmp.path().join("pigcode.db")).expect("open storage");
    let project = storage
        .create_project(NewProject {
            id: None,
            root_path: tmp.path().to_string_lossy().into_owned(),
            name: "demo".to_owned(),
            created_at: None,
        })
        .await
        .expect("create project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Claude test".to_owned(),
            default_agent_id: CLAUDE_ADAPTER_ID.to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    let session = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread.id.clone(),
            agent_id: CLAUDE_ADAPTER_ID.to_owned(),
            instance_id: None,
            native_session_id: None,
            cwd: tmp.path().to_string_lossy().into_owned(),
            status: pigcode_host::storage::AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("create agent session");
    let run = storage
        .create_run(pigcode_host::storage::NewRun {
            id: None,
            thread_id: thread.id.clone(),
            agent_session_id: session.id,
            status: RunStatus::Running,
            started_at: None,
        })
        .await
        .expect("create run");

    let (events_tx, _) = broadcast::channel(64);
    let bridge = ApprovalBridge::new(storage.clone(), events_tx.clone());
    (tmp, storage, bridge, events_tx, thread.id, run.id)
}

#[tokio::test]
async fn metadata_detect_auth_status_and_timeout_guards() {
    // Use default 5s timeout for normal probes (avoids flaky cold-start Mach-O/AV verification
    // timeouts on freshly compiled binaries), and a dedicated 400ms adapter solely for Case 3.
    let adapter = ClaudeAdapter::new();
    let timeout_adapter = ClaudeAdapter::new().with_detect_timeout(Duration::from_millis(400));
    assert_eq!(adapter.id(), CLAUDE_ADAPTER_ID);
    assert_eq!(adapter.display_name(), CLAUDE_DISPLAY_NAME);
    assert_eq!(
        adapter.features().as_pairs().len(),
        AGENT_FEATURE_FLAG_COUNT
    );
    assert!(
        adapter
            .features()
            .as_pairs()
            .iter()
            .all(|(_, enabled)| *enabled)
    );

    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("detect.log");

    // 1. Logged-in Pro/Max user without API key override
    let mut cfg = mock_launch_config("unused", &capture, None);
    cfg.env
        .insert("MOCK_CLAUDE_AUTH_MODE".to_owned(), "logged_in".to_owned());
    let detection = adapter.detect(&cfg).await.expect("detect logged_in");
    assert!(detection.available);
    assert_eq!(detection.version.as_deref(), Some("2.1.332"));
    let auth = detection.auth.expect("auth parsed");
    assert!(auth.logged_in);
    assert_eq!(auth.auth_method.as_deref(), Some("claude.ai"));
    assert_eq!(auth.subscription_type.as_deref(), Some("max"));
    assert_eq!(auth.email.as_deref(), Some("alice@example.com"));

    // 2. Logged-out JSON with non-zero exit code still parses cleanly
    let mut cfg_out = mock_launch_config("unused", &tmp.path().join("detect_out.log"), None);
    cfg_out.env.insert(
        "MOCK_CLAUDE_AUTH_MODE".to_owned(),
        "logged_out_nonzero".to_owned(),
    );
    let det_out = adapter.detect(&cfg_out).await.expect("detect logged_out");
    assert!(det_out.available);
    let auth_out = det_out.auth.expect("auth parsed even on non-zero exit");
    assert!(!auth_out.logged_in);

    // 3. Hung `--version` triggers timeout on dedicated 400ms adapter and marks unavailable
    let mut cfg_hang = mock_launch_config("unused", &tmp.path().join("detect_hang.log"), None);
    cfg_hang
        .env
        .insert("MOCK_CLAUDE_VERSION_MODE".to_owned(), "hang".to_owned());
    let started = Instant::now();
    let det_hang = timeout_adapter
        .detect(&cfg_hang)
        .await
        .expect("detect timeout");
    assert!(!det_hang.available);
    assert!(
        det_hang
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("timed out")
    );
    assert!(started.elapsed() < Duration::from_secs(3));

    // 4. Nonexistent explicit binaryPath does NOT fall back to system PATH
    let cfg_missing = AgentLaunchConfig {
        binary_path: Some(tmp.path().join("no-such-claude-binary")),
        ..AgentLaunchConfig::default()
    };
    let det_missing = adapter.detect(&cfg_missing).await.expect("detect missing");
    assert!(!det_missing.available);

    // 5. Error JSON lacking `loggedIn` must NOT be misparsed as `logged_in: false`, and must
    //    fall back to `api_key` auth when an explicit API key is configured.
    let mut cfg_unsupported =
        mock_launch_config("unused", &tmp.path().join("detect_unsup.log"), None);
    cfg_unsupported.env.insert(
        "MOCK_CLAUDE_AUTH_MODE".to_owned(),
        "unsupported_json_error".to_owned(),
    );
    let det_unsup_no_key = adapter
        .detect(&cfg_unsupported)
        .await
        .expect("detect unsupported without api key");
    assert!(det_unsup_no_key.available);
    assert_eq!(det_unsup_no_key.auth, None);

    cfg_unsupported.api_key = Some("sk-ant-fallback-test".to_owned());
    let det_unsup_with_key = adapter
        .detect(&cfg_unsupported)
        .await
        .expect("detect unsupported with api key");
    assert!(det_unsup_with_key.available);
    let auth_fallback = det_unsup_with_key
        .auth
        .expect("explicit api_key fallback auth");
    assert!(auth_fallback.logged_in);
    assert_eq!(auth_fallback.auth_method.as_deref(), Some("api_key"));
}

#[tokio::test]
async fn launch_args_permission_mapping_mcp_bridge_and_api_key_preservation() {
    let tmp = TempDir::new().expect("tempdir");
    let capture_default = tmp.path().join("cap_default.log");
    let capture_full = tmp.path().join("cap_full.log");

    let mcp_bridge = McpBridge::start().await.expect("start MCP bridge");
    let endpoint = mcp_bridge.endpoint();
    let adapter = ClaudeAdapter::new();

    // Case 1: approval-required -> `default`, `--permission-prompt-tool stdio`, NO `--permission-prompts`,
    // managed flags filtered from `launch_args`, `--mcp-config` attached, NO `ANTHROPIC_API_KEY` injected.
    let mut cfg_default = mock_launch_config(
        "streaming_and_subagent",
        &capture_default,
        Some(tmp.path().to_path_buf()),
    );
    cfg_default.launch_args = vec![
        "--permission-mode".to_owned(),
        "bypassPermissions".to_owned(),
        "--permission-prompts".to_owned(),
        "none".to_owned(),
        "--output-format=text".to_owned(),
        "--add-dir".to_owned(),
        "/safe/extra".to_owned(),
    ];

    let policy_default = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false)
        .with_model(Some("claude-sonnet-4-5".to_owned()))
        .with_effort(Some("high".to_owned()));

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_1".to_owned(),
            thread_id: ThreadId("thr_1".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy_default.clone(),
            launch_config: cfg_default,
            mcp_endpoint: Some(endpoint.clone()),
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    let (_cancel_ctrl, cancel) = CancelSignal::channel();
    let sink = Arc::new(RecordingSink::default());
    let outcome = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_1".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_1".to_owned()),
                run_id: RunId("run_1".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Run checks".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy: policy_default,
                mcp_endpoint: Some(endpoint.clone()),
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions: Arc::new(DenyAllInteractions),
            },
            sink,
        )
        .await
        .expect("send turn");
    assert_eq!(outcome.native_session_id.as_deref(), Some("sess-stream-1"));
    adapter.dispose(&handle.session_id).await.expect("dispose");

    let cap = read_capture(&capture_default);
    assert!(
        cap.argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "default"])
    );
    assert!(
        cap.argv
            .windows(2)
            .any(|w| w == ["--permission-prompt-tool", "stdio"])
    );
    assert!(
        !cap.argv.iter().any(|a| a == "--permission-prompts"),
        "must omit --permission-prompts host for 2.0.x compatibility"
    );
    assert!(
        !cap.argv
            .iter()
            .any(|a| a == "--allow-dangerously-skip-permissions")
    );
    assert!(
        cap.argv
            .windows(2)
            .any(|w| w == ["--model", "claude-sonnet-4-5"])
    );
    assert!(cap.argv.windows(2).any(|w| w == ["--effort", "high"]));
    assert!(
        cap.argv
            .windows(2)
            .any(|w| w == ["--add-dir", "/safe/extra"])
    );
    assert!(
        !cap.argv.iter().any(|a| a == "bypassPermissions"),
        "managed user flag value must be filtered"
    );

    // Verify `--mcp-config` passes an ephemeral `0o600` temp file + `--strict-mcp-config`
    // (never inline secrets in argv) and is unlinked once the session disposes.
    let mcp_idx = cap
        .argv
        .iter()
        .position(|a| a == "--mcp-config")
        .expect("--mcp-config arg present");
    let mcp_config_path = &cap.argv[mcp_idx + 1];
    assert!(
        !mcp_config_path.trim_start().starts_with('{'),
        "--mcp-config must pass an ephemeral file path rather than inline JSON: {mcp_config_path}"
    );
    assert!(
        cap.argv.iter().any(|a| a == "--strict-mcp-config"),
        "--strict-mcp-config must accompany ephemeral --mcp-config file"
    );
    assert!(
        !Path::new(mcp_config_path).exists(),
        "ephemeral --mcp-config temp file must be removed after session dispose"
    );
    #[cfg(unix)]
    assert_eq!(
        cap.mcp_config_modes.first().map(String::as_str),
        Some("600"),
        "ephemeral --mcp-config file must have 0o600 permissions"
    );
    let mcp_json = cap
        .mcp_config_jsons
        .first()
        .expect("captured --mcp-config JSON content");
    assert_eq!(
        mcp_json["mcpServers"][MCP_SERVER_NAME]["type"],
        Value::String("http".to_owned())
    );
    assert_eq!(
        mcp_json["mcpServers"][MCP_SERVER_NAME]["url"],
        Value::String(endpoint.url.clone())
    );

    // Verify stdin user turn envelope format
    assert_eq!(cap.stdin_messages[0]["type"], "user");
    assert_eq!(cap.stdin_messages[0]["message"]["role"], "user");
    assert_eq!(cap.stdin_messages[0]["message"]["content"], "Run checks");
    assert!(cap.stdin_messages[0]["parent_tool_use_id"].is_null());

    // Only check API key wasn't injected if parent test env doesn't already define one
    if std::env::var_os("ANTHROPIC_API_KEY").is_none() {
        assert_eq!(cap.api_key, None);
    }

    // Case 2: full-access + explicit API key injects `bypassPermissions`,
    // `--allow-dangerously-skip-permissions`, and `ANTHROPIC_API_KEY`.
    let mut cfg_full = mock_launch_config("streaming_and_subagent", &capture_full, None);
    cfg_full.api_key = Some("sk-ant-explicit-key".to_owned());
    let policy_full = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);
    let handle2 = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_2".to_owned(),
            thread_id: ThreadId("thr_2".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy_full.clone(),
            launch_config: cfg_full,
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session 2");
    let (_c2, cancel2) = CancelSignal::channel();
    let _ = adapter
        .send(
            SendTurnRequest {
                session_id: handle2.session_id.clone(),
                host_session_id: "as_2".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_2".to_owned()),
                run_id: RunId("run_2".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Full access".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy: policy_full,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel: cancel2,
                interactions: Arc::new(DenyAllInteractions),
            },
            Arc::new(RecordingSink::default()),
        )
        .await
        .expect("send full-access turn");
    adapter
        .dispose(&handle2.session_id)
        .await
        .expect("dispose 2");

    let cap2 = read_capture(&capture_full);
    assert!(
        cap2.argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "bypassPermissions"])
    );
    assert!(
        cap2.argv
            .iter()
            .any(|a| a == "--allow-dangerously-skip-permissions")
    );
    assert_eq!(cap2.api_key.as_deref(), Some("sk-ant-explicit-key"));

    mcp_bridge.shutdown().await;
}

#[tokio::test]
async fn streaming_deltas_last_text_dedup_and_subagent_parent_tool_use_id_grouping() {
    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("cap_stream.log");
    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_stream".to_owned(),
            thread_id: ThreadId("thr_stream".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config("streaming_and_subagent", &capture, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let sink = Arc::new(RecordingSink::default());
    let outcome = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_stream".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_stream".to_owned()),
                run_id: RunId("run_stream".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Inspect workspace".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions: Arc::new(DenyAllInteractions),
            },
            sink.clone(),
        )
        .await
        .expect("send streaming turn");
    adapter.dispose(&handle.session_id).await.expect("dispose");

    assert_eq!(outcome.native_session_id.as_deref(), Some("sess-stream-1"));
    assert_eq!(outcome.stop_reason.as_deref(), Some("end_turn"));

    let events = sink.snapshot();

    // SessionStarted captured
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionStarted { native_session_id, model_id }
            if native_session_id == "sess-stream-1" && model_id.as_deref() == Some("claude-sonnet-4-5")
    )));

    // Reasoning delta + completed reasoning
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Delta { kind: DeltaKind::Reasoning, delta, parent_tool_use_id: None, .. }
            if delta == "Planning steps..."
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Reasoning { text, parent_tool_use_id: None } if text == "Planning steps..."
    )));

    // Tool input JSON delta linked to `toolu_bash_1`, plus ToolStarted & ToolCompleted
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Delta { kind: DeltaKind::Tool, tool_id: Some(tid), .. } if tid == "toolu_bash_1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolStarted { tool_id, tool_name, parent_tool_use_id: None, .. }
            if tool_id == "toolu_bash_1" && tool_name == "Bash"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCompleted { tool_id, tool_name, is_error: false, output: Some(out), parent_tool_use_id: None }
            if tool_id == "toolu_bash_1" && tool_name == "Bash" && out == "Finished dev profile"
    )));

    // PlanUpdated parsed from TodoWrite
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::PlanUpdated { steps }
            if steps.len() == 2
                && steps[0].status == PlanStepStatus::Completed
                && steps[1].status == PlanStepStatus::InProgress
    )));

    // Subagent lifecycle & nested `parent_tool_use_id` attribution
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SubagentStarted { tool_id, name: Some(name), .. }
            if tool_id == "toolu_sub_1" && name == "Explore crate"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Delta { kind: DeltaKind::Text, delta, parent_tool_use_id: Some(parent), .. }
            if delta == "Subagent finding" && parent == "toolu_sub_1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolStarted { tool_id, tool_name, parent_tool_use_id: Some(parent), .. }
            if tool_id == "toolu_read_sub" && tool_name == "Read" && parent == "toolu_sub_1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCompleted { tool_id, tool_name, parent_tool_use_id: Some(parent), .. }
            if tool_id == "toolu_read_sub" && tool_name == "Read" && parent == "toolu_sub_1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::MessageAssistant { text, parent_tool_use_id: Some(parent) }
            if text == "Subagent finding" && parent == "toolu_sub_1"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SubagentCompleted { tool_id, is_error: false, summary: Some(sum) }
            if tool_id == "toolu_sub_1" && sum == "Subagent complete"
    )));

    // Root streaming text deltas + `lastText` deduplication (only ONE root MessageAssistant!)
    let root_deltas: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Delta {
                kind: DeltaKind::Text,
                delta,
                parent_tool_use_id: None,
                ..
            } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(root_deltas, "Hello Pigcode!");

    let root_messages: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageAssistant {
                text,
                parent_tool_use_id: None,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        root_messages,
        vec!["Hello Pigcode!"],
        "duplicate assistant snapshot and result.result must be deduplicated via lastText"
    );
}

#[tokio::test]
async fn can_use_tool_three_approval_decisions_and_updated_permissions_via_approval_bridge() {
    let (tmp, _storage, bridge, events_tx, thread_id, run_id) =
        setup_test_storage_and_bridge().await;
    let capture = tmp.path().join("cap_approvals.log");
    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let bridge_endpoint = pigcode_host::agents::McpBridgeEndpoint {
        addr: "127.0.0.1:4199".parse().expect("loopback addr"),
        path: "/mcp/s/test_claude_tok".to_owned(),
        url: "http://127.0.0.1:4199/mcp/s/test_claude_tok".to_owned(),
    };
    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_appr".to_owned(),
            thread_id: thread_id.clone(),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config("approvals_three_decisions", &capture, None),
            mcp_endpoint: Some(bridge_endpoint.clone()),
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let interactions = bridge.for_run(
        thread_id.clone(),
        run_id.clone(),
        ItemAttribution::default(),
        cancel.clone(),
        None,
    );

    let mut host_rx = events_tx.subscribe();
    let responder_bridge = bridge.clone();
    let responder = tokio::spawn(async move {
        let mut decisions_applied = 0usize;
        while decisions_applied < 3 {
            let Ok(event) = host_rx.recv().await else {
                break;
            };
            if let HostEvent::RequestPending { request } = event {
                let approval = request.approval.expect("approval payload");
                let (decision, reason) = match decisions_applied {
                    0 => {
                        assert_eq!(approval.tool_name, "Bash");
                        assert_eq!(approval.command.as_deref(), Some("echo once"));
                        assert!(approval.allows_session_grant);
                        (ApprovalDecision::AllowOnce, None)
                    }
                    1 => {
                        assert_eq!(approval.tool_name, "Edit");
                        assert!(approval.allows_session_grant);
                        (ApprovalDecision::AllowForSession, None)
                    }
                    2 => {
                        assert_eq!(approval.tool_name, "Bash");
                        assert_eq!(approval.command.as_deref(), Some("rm -rf /tmp/danger"));
                        (
                            ApprovalDecision::Deny,
                            Some("Dangerous command blocked".to_owned()),
                        )
                    }
                    _ => unreachable!(),
                };
                responder_bridge
                    .respond_approval(&request.id, decision, reason)
                    .await
                    .expect("respond approval");
                decisions_applied += 1;
            }
        }
        decisions_applied
    });

    let sink = Arc::new(RecordingSink::default());
    let outcome = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_appr".to_owned(),
                native_session_id: None,
                thread_id,
                run_id,
                cwd: tmp.path().to_path_buf(),
                prompt: "Exercise approvals".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: Some(bridge_endpoint),
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions,
            },
            sink,
        )
        .await
        .expect("send approvals turn");
    adapter.dispose(&handle.session_id).await.expect("dispose");

    assert_eq!(outcome.native_session_id.as_deref(), Some("sess-appr-1"));
    assert_eq!(responder.await.expect("responder join"), 3);

    let cap = read_capture(&capture);
    let responses: Vec<&Value> = cap
        .stdin_messages
        .iter()
        .filter(|m| m["type"] == "control_response")
        .collect();
    assert_eq!(
        responses.len(),
        4,
        "3 user approvals + 1 auto-approved thread_read"
    );

    // 1. Allow-once: preserves original `updatedInput`, omits `updatedPermissions`
    let r_once = &responses[0]["response"];
    assert_eq!(r_once["subtype"], "success");
    assert_eq!(r_once["request_id"], "req_once");
    assert_eq!(r_once["response"]["behavior"], "allow");
    assert_eq!(r_once["response"]["updatedInput"]["command"], "echo once");
    assert!(r_once["response"].get("updatedPermissions").is_none());

    // 2. Allow-for-session: preserves `updatedInput` AND echoes `updatedPermissions`!
    let r_sess = &responses[1]["response"];
    assert_eq!(r_sess["subtype"], "success");
    assert_eq!(r_sess["request_id"], "req_sess");
    assert_eq!(r_sess["response"]["behavior"], "allow");
    assert_eq!(
        r_sess["response"]["updatedInput"]["file_path"],
        "src/main.rs"
    );
    assert_eq!(
        r_sess["response"]["updatedPermissions"][0]["type"],
        "addRules"
    );
    assert_eq!(
        r_sess["response"]["updatedPermissions"][0]["destination"],
        "session"
    );

    // 3. Deny: behavior == "deny" with reason message
    let r_deny = &responses[2]["response"];
    assert_eq!(r_deny["subtype"], "success");
    assert_eq!(r_deny["request_id"], "req_deny");
    assert_eq!(r_deny["response"]["behavior"], "deny");
    assert_eq!(r_deny["response"]["message"], "Dangerous command blocked");

    // 4. Built-in `thread_read` auto-allowed without surfacing RequestPending
    let r_auto = &responses[3]["response"];
    assert_eq!(r_auto["request_id"], "req_auto");
    assert_eq!(r_auto["response"]["behavior"], "allow");
    assert_eq!(r_auto["response"]["updatedInput"]["threadId"], "thr_1");
}

#[tokio::test]
async fn ask_user_question_writes_updated_input_answers_via_approval_bridge() {
    let (tmp, _storage, bridge, events_tx, thread_id, run_id) =
        setup_test_storage_and_bridge().await;
    let capture = tmp.path().join("cap_ask.log");
    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_ask".to_owned(),
            thread_id: thread_id.clone(),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config("ask_user_question", &capture, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let interactions = bridge.for_run(
        thread_id.clone(),
        run_id.clone(),
        ItemAttribution::default(),
        cancel.clone(),
        None,
    );

    let mut host_rx = events_tx.subscribe();
    let responder_bridge = bridge.clone();
    let responder = tokio::spawn(async move {
        while let Ok(event) = host_rx.recv().await {
            if let HostEvent::RequestPending { request } = event {
                let questions = request.questions.expect("question items");
                assert_eq!(questions.len(), 2);
                assert!(!questions[0].multi_select);
                assert!(questions[1].multi_select);

                responder_bridge
                    .answer_question(
                        &request.id,
                        vec![
                            QuestionAnswer {
                                question_id: questions[0].id.clone(),
                                selected: vec!["Rust".to_owned()],
                                custom_text: None,
                            },
                            QuestionAnswer {
                                question_id: questions[1].id.clone(),
                                selected: vec!["Streaming".to_owned(), "Approvals".to_owned()],
                                custom_text: Some("Checkpoints".to_owned()),
                            },
                        ],
                    )
                    .await
                    .expect("answer question");
                break;
            }
        }
    });

    let _outcome = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_ask".to_owned(),
                native_session_id: None,
                thread_id,
                run_id,
                cwd: tmp.path().to_path_buf(),
                prompt: "Clarify choices".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions,
            },
            Arc::new(RecordingSink::default()),
        )
        .await
        .expect("send ask_user_question turn");
    adapter.dispose(&handle.session_id).await.expect("dispose");
    responder.await.expect("responder join");

    let cap = read_capture(&capture);
    let ctrl_resp = cap
        .stdin_messages
        .iter()
        .find(|m| m["type"] == "control_response")
        .expect("captured AskUserQuestion control_response");
    let body = &ctrl_resp["response"]["response"];
    assert_eq!(body["behavior"], "allow");
    assert_eq!(
        body["updatedInput"]["questions"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        body["updatedInput"]["answers"]["Preferred language?"],
        "Rust"
    );
    assert_eq!(
        body["updatedInput"]["answers"]["Enabled capabilities?"],
        "Streaming, Approvals, Checkpoints"
    );
}

#[tokio::test]
async fn exit_plan_mode_sets_mode_switch_flag_sends_set_mode_and_emits_policy_mode_changed() {
    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("cap_plan.log");
    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, true);

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_plan".to_owned(),
            thread_id: ThreadId("thr_plan".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config("exit_plan_mode", &capture, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create plan session");

    let saw_mode_switch = Arc::new(Mutex::new(false));
    let saw_clone = Arc::clone(&saw_mode_switch);
    let interactions = Arc::new(ScriptedInteractions {
        on_approval: Arc::new(move |req| {
            assert_eq!(req.payload.tool_name, "ExitPlanMode");
            assert!(
                req.is_mode_switch,
                "ExitPlanMode MUST set is_mode_switch = true"
            );
            *saw_clone.lock().unwrap_or_else(|p| p.into_inner()) = true;
            ApprovalResolution {
                decision: ApprovalDecision::AllowOnce,
                reason: None,
                updated_permissions: None,
                updated_input: None,
                auto_approved: false,
            }
        }),
        on_question: Arc::new(|_| QuestionResolution::cancelled("unused")),
    });

    let (_ctrl, cancel) = CancelSignal::channel();
    let sink = Arc::new(RecordingSink::default());
    let _outcome = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_plan".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_plan".to_owned()),
                run_id: RunId("run_plan".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Draft and exit plan".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions,
            },
            sink.clone(),
        )
        .await
        .expect("send exit_plan_mode turn");
    adapter.dispose(&handle.session_id).await.expect("dispose");

    assert!(*saw_mode_switch.lock().unwrap_or_else(|p| p.into_inner()));

    let cap = read_capture(&capture);
    assert!(
        cap.argv
            .windows(2)
            .any(|w| w == ["--permission-mode", "plan"])
    );
    let ctrl_resp = cap
        .stdin_messages
        .iter()
        .find(|m| m["type"] == "control_response")
        .expect("captured ExitPlanMode control_response");
    let body = &ctrl_resp["response"]["response"];
    assert_eq!(body["behavior"], "allow");
    assert_eq!(body["updatedPermissions"][0]["type"], "setMode");
    assert_eq!(body["updatedPermissions"][0]["mode"], "acceptEdits");
    assert_eq!(body["updatedPermissions"][0]["destination"], "session");

    assert!(sink.snapshot().iter().any(|e| matches!(
        e,
        AgentEvent::PolicyModeChanged {
            permission_mode: Some(PermissionMode::AutoAcceptEdits),
            plan_mode: Some(false),
        }
    )));
}

#[tokio::test]
async fn graceful_interrupt_completes_via_control_request_within_grace_window() {
    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("cap_graceful_int.log");
    let process_tree = ProcessTreeRegistry::new(tmp.path());
    let adapter = ClaudeAdapter::with_process_tree(process_tree.clone());
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_int".to_owned(),
            thread_id: ThreadId("thr_int".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config(
                "graceful_interrupt",
                &capture,
                Some(tmp.path().to_path_buf()),
            ),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let sink = Arc::new(RecordingSink::default());
    let adapter_for_int = adapter.clone();
    let sid_for_int = handle.session_id.clone();
    let run_id = RunId("run_int".to_owned());
    let run_id_for_int = run_id.clone();

    let started = Instant::now();
    let interrupt_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        adapter_for_int
            .interrupt(&sid_for_int, &run_id_for_int)
            .await
            .expect("interrupt call");
    });

    let err = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_int".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_int".to_owned()),
                run_id,
                cwd: tmp.path().to_path_buf(),
                prompt: "Long running turn".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions: Arc::new(DenyAllInteractions),
            },
            sink,
        )
        .await
        .expect_err("turn should end with Interrupted");
    interrupt_task.await.expect("interrupt task join");
    let elapsed = started.elapsed();

    assert!(
        err.is_interrupted(),
        "expected Interrupted error, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "graceful interrupt should finish well before the 3s timeout, took {elapsed:?}"
    );

    adapter.dispose(&handle.session_id).await.expect("dispose");
    assert!(
        process_tree
            .list_tracked()
            .expect("list tracked")
            .is_empty(),
        "agent-processes.json must be clean after dispose"
    );

    let cap = read_capture(&capture);
    assert!(
        cap.stdin_messages
            .iter()
            .any(|m| { m["type"] == "control_request" && m["request"]["subtype"] == "interrupt" })
    );
}

#[tokio::test]
async fn hung_interrupt_escalates_after_3s_timeout_to_process_tree_force_kill() {
    assert_eq!(DEFAULT_INTERRUPT_GRACE, Duration::from_secs(3));

    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("cap_hang_int.log");
    let grandchild_pid_file = tmp.path().join("grandchild.pid");
    let process_tree = ProcessTreeRegistry::new(tmp.path());
    // Uses real 3s default `interrupt_grace` and short `terminate_grace` after escalation.
    let adapter = ClaudeAdapter::with_process_tree(process_tree.clone())
        .with_terminate_grace(Duration::from_millis(250));
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let mut cfg = mock_launch_config(
        "hang_interrupt_with_grandchild",
        &capture,
        Some(tmp.path().to_path_buf()),
    );
    cfg.env.insert(
        "MOCK_CLAUDE_GRANDCHILD_PID_FILE".to_owned(),
        grandchild_pid_file.to_string_lossy().into_owned(),
    );

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_hang".to_owned(),
            thread_id: ThreadId("thr_hang".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: cfg,
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create hang session");

    let (cancel_ctrl, cancel) = CancelSignal::channel();
    let grandchild_path_wait = grandchild_pid_file.clone();
    let trigger_task = tokio::spawn(async move {
        // Wait until grandchild PID file is created so we know the full process tree is live.
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(5) {
            if fs::metadata(&grandchild_path_wait).is_ok_and(|m| m.len() > 0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let grandchild_pid: u32 = fs::read_to_string(&grandchild_path_wait)
            .expect("read grandchild pid")
            .trim()
            .parse()
            .expect("parse grandchild pid");
        let grandchild_start = query_process_start_time(grandchild_pid);
        let trigger_at = Instant::now();
        cancel_ctrl.cancel();
        (grandchild_pid, grandchild_start, trigger_at)
    });

    let err = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_hang".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_hang".to_owned()),
                run_id: RunId("run_hang".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Hang forever".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions: Arc::new(DenyAllInteractions),
            },
            Arc::new(RecordingSink::default()),
        )
        .await
        .expect_err("hung turn must end with Interrupted");

    let (grandchild_pid, grandchild_start, trigger_at) = trigger_task.await.expect("trigger join");
    let since_trigger = trigger_at.elapsed();

    assert!(
        err.is_interrupted(),
        "expected Interrupted error, got {err:?}"
    );
    assert!(
        since_trigger >= Duration::from_millis(2_800),
        "must wait the 3s graceful interrupt window before escalating; elapsed={since_trigger:?}"
    );
    assert!(
        since_trigger < Duration::from_secs(10),
        "escalation should finish promptly after 3s; elapsed={since_trigger:?}"
    );

    // Give the OS a brief moment to complete process reaping, then assert grandchild is dead.
    let mut still_same_grandchild = true;
    for _ in 0..20 {
        still_same_grandchild = match (grandchild_start, query_process_start_time(grandchild_pid)) {
            (Some(recorded), Some(live)) => start_time_matches(recorded, live),
            (_, None) => false,
            (None, Some(_)) => true,
        };
        if !still_same_grandchild {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !still_same_grandchild,
        "grandchild process pid={grandchild_pid} must be terminated by process_tree escalation"
    );

    assert!(
        process_tree
            .list_tracked()
            .expect("list tracked")
            .is_empty(),
        "force-terminated process must be unregistered from agent-processes.json"
    );
    adapter.dispose(&handle.session_id).await.expect("dispose");
}

#[tokio::test]
async fn unknown_events_and_unknown_control_subtypes_are_tolerated_without_crashing() {
    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("cap_unk.log");
    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_unk".to_owned(),
            thread_id: ThreadId("thr_unk".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config("unknown_events", &capture, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let sink = Arc::new(RecordingSink::default());
    let outcome = adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_unk".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_unk".to_owned()),
                run_id: RunId("run_unk".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Test forward compatibility".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel,
                interactions: Arc::new(DenyAllInteractions),
            },
            sink.clone(),
        )
        .await
        .expect("unknown events must not fail the turn");
    adapter.dispose(&handle.session_id).await.expect("dispose");

    assert_eq!(outcome.native_session_id.as_deref(), Some("sess-unk-1"));
    assert!(sink.snapshot().iter().any(|e| matches!(
        e,
        AgentEvent::MessageAssistant { text, parent_tool_use_id: None }
            if text == "Survived unknown frames."
    )));

    // Verify host replied with a clean error `control_response` to unknown control subtype
    let cap = read_capture(&capture);
    assert!(cap.stdin_messages.iter().any(|m| {
        m["type"] == "control_response"
            && m["response"]["subtype"] == "error"
            && m["response"]["request_id"] == "unk_ctrl_1"
    }));
}

#[tokio::test]
async fn initialize_discovers_models_and_commands_and_falls_back_to_claude_fallback_models() {
    let tmp = TempDir::new().expect("tempdir");
    let adapter = ClaudeAdapter::new().with_init_probe_timeout(Duration::from_secs(3));

    // 1. Successful initialize returns dynamic models + slash commands
    let cfg_ok = mock_launch_config("initialize_ok", &tmp.path().join("init_ok.log"), None);
    let models = adapter.list_models(&cfg_ok).await.expect("list_models ok");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["default", "claude-sonnet-4-5", "claude-opus-4-1"]);
    assert_eq!(models[1].context_window, Some(200_000));

    let commands = adapter
        .list_commands(&cfg_ok)
        .await
        .expect("list_commands ok");
    let cmd_names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(cmd_names, vec!["compact", "review"]);

    // 2. Error initialize falls back to `CLAUDE_FALLBACK_MODELS`
    let cfg_err = mock_launch_config("initialize_error", &tmp.path().join("init_err.log"), None);
    let fallback_on_err = adapter
        .list_models(&cfg_err)
        .await
        .expect("list_models fallback on error");
    assert_eq!(fallback_on_err, fallback_models());
    assert_eq!(fallback_on_err.len(), CLAUDE_FALLBACK_MODELS.len());

    // 3. Abrupt CLI exit or missing binary falls back to `CLAUDE_FALLBACK_MODELS`
    let cfg_exit = mock_launch_config(
        "initialize_exit_empty",
        &tmp.path().join("init_exit.log"),
        None,
    );
    assert_eq!(
        adapter.list_models(&cfg_exit).await.expect("fallback exit"),
        fallback_models()
    );
    let cfg_missing = AgentLaunchConfig {
        binary_path: Some(tmp.path().join("nonexistent-claude")),
        ..AgentLaunchConfig::default()
    };
    assert_eq!(
        adapter
            .list_models(&cfg_missing)
            .await
            .expect("fallback missing"),
        fallback_models()
    );

    // 4. Large >128 KiB stderr output during initialize probe never deadlocks on pipe buffer
    let cfg_noisy = mock_launch_config(
        "initialize_noisy_stderr",
        &tmp.path().join("init_noisy.log"),
        None,
    );
    let noisy_models = adapter
        .list_models(&cfg_noisy)
        .await
        .expect("list_models noisy stderr");
    assert_eq!(noisy_models.len(), 1);
    assert_eq!(noisy_models[0].display_name, "Noisy Sonnet");
}

#[tokio::test]
async fn session_not_found_detected_from_result_and_stderr_and_recovers_via_scheduler_handoff() {
    let tmp = TempDir::new().expect("tempdir");
    let adapter = Arc::new(ClaudeAdapter::new());
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    // 1. Direct stderr-only session-not-found exit
    let handle_stderr = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_snf_stderr".to_owned(),
            thread_id: ThreadId("thr_snf".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: Some("gone-stderr-404".to_owned()),
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config(
                "session_not_found_stderr",
                &tmp.path().join("snf_stderr.log"),
                None,
            ),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");
    let (_c1, cancel1) = CancelSignal::channel();
    let err_stderr = adapter
        .send(
            SendTurnRequest {
                session_id: handle_stderr.session_id.clone(),
                host_session_id: "as_snf_stderr".to_owned(),
                native_session_id: Some("gone-stderr-404".to_owned()),
                thread_id: ThreadId("thr_snf".to_owned()),
                run_id: RunId("run_snf_1".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Resume me".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy: policy.clone(),
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: String::new(),
                cancel: cancel1,
                interactions: Arc::new(DenyAllInteractions),
            },
            Arc::new(RecordingSink::default()),
        )
        .await
        .expect_err("stderr session not found");
    assert!(adapter.is_session_not_found(&err_stderr));
    assert!(matches!(err_stderr, AgentError::SessionNotFound { .. }));
    adapter
        .dispose(&handle_stderr.session_id)
        .await
        .expect("dispose");

    // 2. End-to-end RunScheduler single-retry 16k-token handoff on missing resumed session!
    let storage = StorageHandle::open(tmp.path().join("scheduler.db")).expect("open db");
    let project = storage
        .create_project(NewProject {
            id: None,
            root_path: tmp.path().to_string_lossy().into_owned(),
            name: "handoff-demo".to_owned(),
            created_at: None,
        })
        .await
        .expect("create project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Handoff thread".to_owned(),
            default_agent_id: CLAUDE_ADAPTER_ID.to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");
    storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread.id.clone(),
            agent_id: CLAUDE_ADAPTER_ID.to_owned(),
            instance_id: None,
            native_session_id: Some("stale-sess-404".to_owned()),
            cwd: tmp.path().to_string_lossy().into_owned(),
            status: pigcode_host::storage::AgentSessionStatus::Orphaned,
            created_at: None,
        })
        .await
        .expect("seed stale session");

    let registry = AgentRegistry::new();
    registry.register(adapter);
    let scheduler = RunScheduler::new(
        storage.clone(),
        CheckpointEngine::new(GitCli::new()),
        registry,
        SchedulerConfig {
            host_id: HostId("local".to_owned()),
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        },
    );

    let mut req = StartRunRequest::new(thread.id.clone(), "Continue work");
    req.launch_config = Some(mock_launch_config(
        "session_not_found_result",
        &tmp.path().join("snf_handoff.log"),
        Some(tmp.path().to_path_buf()),
    ));
    let started = scheduler.start_run(req).await.expect("start run");
    let report = scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("completion report");

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.handoff_retries, 1);

    let sessions = storage
        .list_agent_sessions(thread.id)
        .await
        .expect("list sessions");
    assert!(
        sessions
            .iter()
            .any(|s| s.native_session_id.as_deref() == Some("sess-fresh-recovered"))
    );
    scheduler.shutdown().await;
}

#[tokio::test]
async fn multi_turn_reuses_live_process_until_disposed() {
    let tmp = TempDir::new().expect("tempdir");
    let capture = tmp.path().join("cap_multi.log");
    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_multi".to_owned(),
            thread_id: ThreadId("thr_multi".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: mock_launch_config("multi_turn", &capture, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create session");

    for turn in 1..=2 {
        let (_c, cancel) = CancelSignal::channel();
        let sink = Arc::new(RecordingSink::default());
        let outcome = adapter
            .send(
                SendTurnRequest {
                    session_id: handle.session_id.clone(),
                    host_session_id: "as_multi".to_owned(),
                    native_session_id: None,
                    thread_id: ThreadId("thr_multi".to_owned()),
                    run_id: RunId(format!("run_multi_{turn}")),
                    cwd: tmp.path().to_path_buf(),
                    prompt: format!("Prompt {turn}"),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                    policy: policy.clone(),
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                    cancel,
                    interactions: Arc::new(DenyAllInteractions),
                },
                sink.clone(),
            )
            .await
            .expect("send turn");
        assert_eq!(outcome.native_session_id.as_deref(), Some("sess-multi-1"));
        assert!(sink.snapshot().iter().any(|e| matches!(
            e,
            AgentEvent::MessageAssistant { text, parent_tool_use_id: None }
                if text == &format!("Turn {turn} ok")
        )));
    }

    adapter.dispose(&handle.session_id).await.expect("dispose");
    let cap = read_capture(&capture);
    assert_eq!(
        cap.argvs.len(),
        1,
        "unchanged policy reuses resident process"
    );
    let user_turns: Vec<&Value> = cap
        .stdin_messages
        .iter()
        .filter(|m| m["type"] == "user")
        .collect();
    assert_eq!(user_turns.len(), 2);
}

#[tokio::test]
async fn multi_turn_respawns_on_policy_change_syncs_exit_plan_mode_and_forks_once() {
    let tmp = TempDir::new().expect("tempdir");
    let adapter = ClaudeAdapter::new();

    // Part A: Policy change between turns respawns with updated flags & `--resume <native_id>`.
    let cap_policy_path = tmp.path().join("cap_policy_change.log");
    let policy_t1 = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false)
        .with_model(Some("sonnet".to_owned()));
    let policy_t2 = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, false)
        .with_model(Some("opus".to_owned()));

    let h_policy = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_pol".to_owned(),
            thread_id: ThreadId("thr_pol".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy_t1.clone(),
            launch_config: mock_launch_config("multi_turn", &cap_policy_path, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create policy session");

    for (turn, pol) in [(1u32, policy_t1), (2u32, policy_t2)] {
        let (_c, cancel) = CancelSignal::channel();
        let _ = adapter
            .send(
                SendTurnRequest {
                    session_id: h_policy.session_id.clone(),
                    host_session_id: "as_pol".to_owned(),
                    native_session_id: None,
                    thread_id: ThreadId("thr_pol".to_owned()),
                    run_id: RunId(format!("run_pol_{turn}")),
                    cwd: tmp.path().to_path_buf(),
                    prompt: format!("Policy turn {turn}"),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                    policy: pol,
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                    cancel,
                    interactions: Arc::new(DenyAllInteractions),
                },
                Arc::new(RecordingSink::default()),
            )
            .await
            .expect("send policy turn");
    }
    adapter
        .dispose(&h_policy.session_id)
        .await
        .expect("dispose");

    let cap_pol = read_capture(&cap_policy_path);
    assert_eq!(
        cap_pol.argvs.len(),
        2,
        "policy change must respawn with new CLI flags instead of reusing stale process"
    );
    assert!(
        cap_pol.argvs[0]
            .windows(2)
            .any(|w| w == ["--model", "sonnet"])
    );
    assert!(
        cap_pol.argvs[0]
            .windows(2)
            .any(|w| w == ["--permission-mode", "default"])
    );
    assert!(
        cap_pol.argvs[1]
            .windows(2)
            .any(|w| w == ["--model", "opus"])
    );
    assert!(
        cap_pol.argvs[1]
            .windows(2)
            .any(|w| w == ["--permission-mode", "acceptEdits"])
    );
    assert!(
        cap_pol.argvs[1]
            .windows(2)
            .any(|w| w == ["--resume", "sess-multi-1"])
    );

    // Part B: `ExitPlanMode` syncs active resident policy so Turn 2 with updated policy reuses process.
    let cap_plan_path = tmp.path().join("cap_plan_sync.log");
    let plan_t1 = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, true);
    let plan_t2 = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, false);
    let h_plan = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_plan_sync".to_owned(),
            thread_id: ThreadId("thr_plan_sync".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: plan_t1.clone(),
            launch_config: mock_launch_config("exit_plan_then_multi_turn", &cap_plan_path, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create plan sync session");

    let allow_plan = Arc::new(ScriptedInteractions {
        on_approval: Arc::new(|_| ApprovalResolution {
            decision: ApprovalDecision::AllowOnce,
            reason: None,
            updated_permissions: None,
            updated_input: None,
            auto_approved: false,
        }),
        on_question: Arc::new(|_| QuestionResolution::cancelled("unused")),
    });

    for (turn, pol) in [(1u32, plan_t1), (2u32, plan_t2)] {
        let (_c, cancel) = CancelSignal::channel();
        let _ = adapter
            .send(
                SendTurnRequest {
                    session_id: h_plan.session_id.clone(),
                    host_session_id: "as_plan_sync".to_owned(),
                    native_session_id: None,
                    thread_id: ThreadId("thr_plan_sync".to_owned()),
                    run_id: RunId(format!("run_plan_sync_{turn}")),
                    cwd: tmp.path().to_path_buf(),
                    prompt: format!("Plan turn {turn}"),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                    policy: pol,
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                    cancel,
                    interactions: allow_plan.clone(),
                },
                Arc::new(RecordingSink::default()),
            )
            .await
            .expect("send plan sync turn");
    }
    adapter.dispose(&h_plan.session_id).await.expect("dispose");

    let cap_plan = read_capture(&cap_plan_path);
    assert_eq!(
        cap_plan.argvs.len(),
        1,
        "resident process policy synced after ExitPlanMode should be reused without respawn"
    );

    // Part C: `fork_session: true` passes `--fork-session` ONLY once, never again on respawn.
    let cap_fork_path = tmp.path().join("cap_fork_once.log");
    let fork_policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);
    let h_fork = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_fork".to_owned(),
            thread_id: ThreadId("thr_fork".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: Some("orig-parent-sess".to_owned()),
            fork_session: true,
            policy: fork_policy.clone(),
            launch_config: mock_launch_config("fork_once_single_turn", &cap_fork_path, None),
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: None,
            capabilities_fingerprint: String::new(),
        })
        .await
        .expect("create fork session");

    for turn in 1..=2 {
        let (_c, cancel) = CancelSignal::channel();
        let _ = adapter
            .send(
                SendTurnRequest {
                    session_id: h_fork.session_id.clone(),
                    host_session_id: "as_fork".to_owned(),
                    native_session_id: Some("orig-parent-sess".to_owned()),
                    thread_id: ThreadId("thr_fork".to_owned()),
                    run_id: RunId(format!("run_fork_{turn}")),
                    cwd: tmp.path().to_path_buf(),
                    prompt: format!("Fork turn {turn}"),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                    policy: fork_policy.clone(),
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: String::new(),
                    cancel,
                    interactions: Arc::new(DenyAllInteractions),
                },
                Arc::new(RecordingSink::default()),
            )
            .await
            .expect("send fork turn");
    }
    adapter.dispose(&h_fork.session_id).await.expect("dispose");

    let cap_fork = read_capture(&cap_fork_path);
    assert_eq!(cap_fork.argvs.len(), 2);
    assert!(
        cap_fork.argvs[0]
            .windows(2)
            .any(|w| w == ["--resume", "orig-parent-sess"])
    );
    assert!(cap_fork.argvs[0].iter().any(|a| a == "--fork-session"));
    assert!(
        cap_fork.argvs[1]
            .windows(2)
            .any(|w| w == ["--resume", "sess-forked-1"]),
        "respawn after fork must resume the newly forked native session ID"
    );
    assert!(
        !cap_fork.argvs[1].iter().any(|a| a == "--fork-session"),
        "respawn after initial fork must NOT pass --fork-session a second time"
    );
}

/// Replays a single NDJSON fixture through `parse_wire_message`, `StreamNormalizer`, and
/// `control` builders, asserting zero parse errors, valid control responses, and expected
/// normalized semantics.
fn replay_ndjson_fixture_contents(file_label: &str, contents: &str) -> ReplaySummary {
    let mut normalizer = StreamNormalizer::new(None);
    let mut summary = ReplaySummary::default();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, true);

    for (line_no, raw_line) in contents.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        summary.json_lines += 1;

        let raw_json: Value = serde_json::from_str(trimmed).unwrap_or_else(|err| {
            panic!(
                "fixture `{file_label}` line {}: invalid JSON: {err}",
                line_no + 1
            )
        });
        assert!(
            raw_json.is_object(),
            "fixture `{file_label}` line {}: expected JSON object",
            line_no + 1
        );

        let parsed = parse_wire_message(trimmed).unwrap_or_else(|err| {
            panic!(
                "fixture `{file_label}` line {}: parse_wire_message failed: {err}",
                line_no + 1
            )
        });

        match parsed {
            ClaudeWireMessage::Unknown => summary.unknown_frames += 1,
            other => match normalizer.normalize_message(other) {
                NormalizedAction::Events(events) => {
                    for ev in events {
                        summary.record_event(&ev);
                    }
                }
                NormalizedAction::ControlRequest(ctrl) => {
                    summary.control_requests += 1;
                    if let InboundControlRequestPayload::CanUseTool {
                        tool_name,
                        input,
                        permission_suggestions,
                        ..
                    } = ctrl.request
                    {
                        if tool_name == "AskUserQuestion" {
                            let items = parse_ask_user_question_items(&input);
                            let synthetic_answers: Vec<QuestionAnswer> = items
                                .iter()
                                .map(|q| QuestionAnswer {
                                    question_id: q.id.clone(),
                                    selected: q
                                        .options
                                        .first()
                                        .map(|o| vec![o.label.clone()])
                                        .unwrap_or_default(),
                                    custom_text: q.options.is_empty().then(|| "custom".to_owned()),
                                })
                                .collect();
                            let updated = build_ask_user_question_updated_input(
                                &input,
                                &items,
                                &synthetic_answers,
                            );
                            let resp = build_can_use_tool_allow_response(
                                &ctrl.request_id,
                                &input,
                                Some(updated),
                                None,
                            );
                            assert_eq!(resp["response"]["response"]["behavior"], "allow");
                            assert!(
                                resp["response"]["response"]["updatedInput"]["answers"].is_object()
                            );
                            summary.ask_user_questions += 1;
                        } else if tool_name == "ExitPlanMode" {
                            let (perms, _) = build_exit_plan_mode_permissions(
                                &policy,
                                ApprovalDecision::AllowOnce,
                                permission_suggestions,
                            );
                            let resp = build_can_use_tool_allow_response(
                                &ctrl.request_id,
                                &input,
                                None,
                                Some(perms),
                            );
                            assert_eq!(resp["response"]["response"]["behavior"], "allow");
                            summary.exit_plan_modes += 1;
                        } else {
                            let allow_once = build_can_use_tool_allow_response(
                                &ctrl.request_id,
                                &input,
                                None,
                                None,
                            );
                            assert_eq!(allow_once["response"]["response"]["behavior"], "allow");
                            let allow_session = build_can_use_tool_allow_response(
                                &ctrl.request_id,
                                &input,
                                None,
                                permission_suggestions,
                            );
                            assert_eq!(allow_session["response"]["response"]["behavior"], "allow");
                            let deny =
                                build_can_use_tool_deny_response(&ctrl.request_id, "denied", false);
                            assert_eq!(deny["response"]["response"]["behavior"], "deny");
                            summary.tool_approvals += 1;
                        }
                    }
                }
                NormalizedAction::ControlResponse(_) => {
                    summary.control_responses += 1;
                }
                NormalizedAction::Completed { events, .. } => {
                    for ev in events {
                        summary.record_event(&ev);
                    }
                    summary.terminal_results += 1;
                }
                NormalizedAction::Failed { events, .. } => {
                    for ev in events {
                        summary.record_event(&ev);
                    }
                    summary.terminal_errors += 1;
                }
            },
        }
    }

    summary
}

#[derive(Debug, Default)]
struct ReplaySummary {
    json_lines: usize,
    unknown_frames: usize,
    session_starts: usize,
    deltas: usize,
    assistant_messages: usize,
    control_requests: usize,
    control_responses: usize,
    tool_approvals: usize,
    ask_user_questions: usize,
    exit_plan_modes: usize,
    terminal_results: usize,
    terminal_errors: usize,
}

impl ReplaySummary {
    fn record_event(&mut self, ev: &AgentEvent) {
        match ev {
            AgentEvent::SessionStarted { .. } => self.session_starts += 1,
            AgentEvent::Delta { .. } => self.deltas += 1,
            AgentEvent::MessageAssistant { .. } => self.assistant_messages += 1,
            _ => {}
        }
    }
}

/// Automatic regression scan hook for M1-15: whenever real sanitized `claude 2.1+` captures
/// exist under `crates/pigcode-host/tests/fixtures/claude_2_1/*.ndjson`, every file is
/// automatically replayed and validated here. Passes cleanly while the directory is absent/empty.
#[test]
fn replay_claude_2_1_golden_fixtures_if_present() {
    // 1. Self-check the replay verifier on synthetic 4-act traces matching M1-15's target fixtures.
    let synthetic_streaming = concat!(
        "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\",\"model\":\"claude-sonnet-4-5\"}\n",
        "{\"type\":\"stream_event\",\"parent_tool_use_id\":null,\"event\":{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}}\n",
        "{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
        "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"hi\",\"session_id\":\"s1\"}\n",
    );
    let s1 =
        replay_ndjson_fixture_contents("synthetic-01-streaming-text.ndjson", synthetic_streaming);
    assert_eq!(s1.session_starts, 1);
    assert_eq!(s1.deltas, 1);
    assert_eq!(s1.assistant_messages, 1);
    assert_eq!(s1.terminal_results, 1);

    let synthetic_ask = concat!(
        "{\"type\":\"control_request\",\"request_id\":\"r1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"AskUserQuestion\",\"input\":{\"questions\":[{\"question\":\"Pick one?\",\"options\":[{\"label\":\"A\"}]}]}}}\n",
        "{\"type\":\"control_request\",\"request_id\":\"r2\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"Bash\",\"input\":{\"command\":\"ls\"}}}\n",
    );
    let s2 = replay_ndjson_fixture_contents("synthetic-02-controls.ndjson", synthetic_ask);
    assert_eq!(s2.ask_user_questions, 1);
    assert_eq!(s2.tool_approvals, 1);

    // 2. Auto-scan `tests/fixtures/claude_2_1/*.ndjson` when populated by M1-15.
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("claude_2_1");
    if !fixture_dir.is_dir() {
        return;
    }

    let mut fixture_files: Vec<PathBuf> = fs::read_dir(&fixture_dir)
        .expect("read tests/fixtures/claude_2_1 directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ndjson"))
        })
        .collect();
    fixture_files.sort();

    if fixture_files.is_empty() {
        return;
    }

    for path in fixture_files {
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("fixture.ndjson");
        let contents = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed reading fixture `{}`: {err}", path.display()));
        let summary = replay_ndjson_fixture_contents(label, &contents);
        assert!(
            summary.json_lines > 0,
            "fixture `{label}` contained no JSON lines"
        );
        assert!(
            summary.terminal_results
                + summary.terminal_errors
                + summary.control_requests
                + summary.deltas
                + summary.session_starts
                > 0,
            "fixture `{label}` produced no recognized Claude stream-json events"
        );
    }
}

#[tokio::test]
async fn claude_adapter_ephemeral_settings_overrides_and_hot_restart_on_capability_change() {
    let tmp = TempDir::new().expect("tempdir");
    let capture_path = tmp.path().join("settings_capture.log");
    let mut cfg = mock_launch_config("multi_turn", &capture_path, Some(tmp.path().to_path_buf()));
    cfg.launch_args = vec![
        "--settings".to_owned(),
        "/should/be/stripped.json".to_owned(),
        "--add-dir".to_owned(),
        "/kept/dir".to_owned(),
    ];

    let adapter = ClaudeAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);
    let initial_settings = serde_json::json!({
        "skillOverrides": {
            "disabled-native-skill": "off"
        }
    });

    let handle = adapter
        .create_session(CreateSessionRequest {
            host_session_id: "as_settings".to_owned(),
            thread_id: ThreadId("thr_settings".to_owned()),
            cwd: tmp.path().to_path_buf(),
            resume_native_session_id: None,
            fork_session: false,
            policy: policy.clone(),
            launch_config: cfg,
            mcp_endpoint: None,
            compiled_mcp: Vec::new(),
            claude_settings_json: Some(initial_settings.clone()),
            capabilities_fingerprint: "fp-v1".to_owned(),
        })
        .await
        .expect("create session");

    // Turn 1: spawns with 0o600 `--settings <profileDir>/runtime/claude-settings-*.json`
    let (_c1, cancel1) = CancelSignal::channel();
    let sink1 = Arc::new(RecordingSink::default());
    adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_settings".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_settings".to_owned()),
                run_id: RunId("run_s1".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Turn 1 with disabled skill".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy: policy.clone(),
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: Some(initial_settings.clone()),
                capabilities_fingerprint: "fp-v1".to_owned(),
                cancel: cancel1,
                interactions: Arc::new(DenyAllInteractions),
            },
            sink1,
        )
        .await
        .expect("send turn 1");

    // Turn 2: capabilities_fingerprint changes + no disabled Claude skills -> live process restarts
    // cleanly without `--settings`, and Turn 1's ephemeral temp file is unlinked!
    let (_c2, cancel2) = CancelSignal::channel();
    let sink2 = Arc::new(RecordingSink::default());
    adapter
        .send(
            SendTurnRequest {
                session_id: handle.session_id.clone(),
                host_session_id: "as_settings".to_owned(),
                native_session_id: None,
                thread_id: ThreadId("thr_settings".to_owned()),
                run_id: RunId("run_s2".to_owned()),
                cwd: tmp.path().to_path_buf(),
                prompt: "Turn 2 after re-enabling skill".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
                policy,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: "fp-v2".to_owned(),
                cancel: cancel2,
                interactions: Arc::new(DenyAllInteractions),
            },
            sink2,
        )
        .await
        .expect("send turn 2");

    adapter.dispose(&handle.session_id).await.expect("dispose");

    let cap = read_capture(&capture_path);
    assert_eq!(
        cap.argvs.len(),
        2,
        "changing capabilities_fingerprint must hot-restart live Claude process"
    );

    let turn1_argv = &cap.argvs[0];
    let settings_idx = turn1_argv
        .iter()
        .position(|a| a == "--settings")
        .expect("turn 1 must pass --settings");
    let settings_path = &turn1_argv[settings_idx + 1];
    assert_ne!(settings_path, "/should/be/stripped.json");
    assert!(
        !turn1_argv.iter().any(|a| a == "/should/be/stripped.json"),
        "conflicting user --settings value must be stripped when Pigcode passes --settings"
    );
    assert!(
        turn1_argv
            .windows(2)
            .any(|w| w == ["--add-dir", "/kept/dir"])
    );
    assert!(
        !Path::new(settings_path).exists(),
        "ephemeral --settings file must be unlinked after restart/dispose"
    );
    assert_eq!(cap.settings_jsons.len(), 1);
    assert_eq!(cap.settings_jsons[0], initial_settings);
    #[cfg(unix)]
    assert_eq!(
        cap.settings_modes.first().map(String::as_str),
        Some("600"),
        "ephemeral --settings file must have 0o600 permissions"
    );
}
