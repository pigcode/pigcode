//! End-to-end integration tests for M1-11 (`pigcode_host::agents::acp`):
//! - RFC 02 §5.3 defaults (`16 MiB`, `90s` setup, `5s` cancel fallback, `3s` close) and catalog
//!   presets/config resolution/binary detection
//! - `initialize` (protocolVersion 1) and `authenticate` retry on `-32000`
//! - `session/new` + `liveOnly` in-memory session reuse + lost-session `SessionNotFound`
//! - `-32002` session loss detection integrated with `RunScheduler` 16k-token handoff retry
//! - `session/load` history replay suppression with metadata capture
//! - `session/set_config_option` with graceful `-32601` degradation to `session/set_mode` and
//!   `session/set_model`
//! - `session/update` full event normalization (streaming delta merge, reasoning, tools, plan,
//!   available commands, current mode update, graceful ignore of unknown variants)
//! - `session/request_permission` integrated with `ApprovalBridge` (normal approvals,
//!   `allow-for-session` grants, `thread_read` auto-approve, `interaction_` single-select
//!   question card, `auto-accept-edits`, `full-access`, and strict `planMode`/`switch_mode`
//!   never-auto-approve guard)
//! - `session/cancel` normal cancellation, default 5s timeout fallback kill, and full process-tree
//!   grandchild cleanup + `session/close` 3s timeout
//! - Hard `16 MiB` single-message size-limit rejection (anti-OOM) and setup timeout cleanup
//! - Local Streamable HTTP `McpBridge` injection (with live HTTP call back into `McpBridge`)
//!   and stdio MCP fallback when `mcpCapabilities.http == false`

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pigcode_host::agents::acp::{
    ACP_ADAPTER_ID, ACP_PROTOCOL_VERSION, ACP_RESOURCE_NOT_FOUND, AcpAdapter, AcpAdapterConfig,
    AcpExtensionContext, AcpExtensionError, AcpExtensionHandler, AcpExtensionRegistry, AcpTimeouts,
    DEFAULT_CANCEL_TIMEOUT, DEFAULT_CLOSE_TIMEOUT, DEFAULT_MAX_MESSAGE_BYTES,
    DEFAULT_SETUP_TIMEOUT, JSONRPC_METHOD_NOT_FOUND, builtin_acp_presets, find_acp_preset,
    resolve_acp_launch,
};
use pigcode_host::agents::{
    AgentAdapter, AgentError, AgentEvent, AgentInteractionHandler, AgentLaunchConfig,
    AgentRegistry, ApprovalRequest, ApprovalResolution, BoxFuture, CancelSignal,
    CreateSessionRequest, ExecutionPolicySnapshot, MCP_SERVER_NAME, McpBridge, ProcessTreeRegistry,
    QuestionRequest, QuestionResolution, RunEventSink, RunScheduler, SESSION_HANDOFF_NOTICE_KEY,
    SchedulerConfig, SendTurnRequest, StartRunRequest,
};
use pigcode_host::capabilities::{CompiledMcpServer, CompiledMcpTransport};
use pigcode_host::git::CheckpointEngine;
use pigcode_host::storage::{
    AgentSessionStatus, NewAgentSession, NewProject, NewThread, NewThreadEvent, StorageHandle,
    ThreadEventsQuery,
};
use pigcode_protocol::{
    ApprovalDecision, DeltaKind, HostEvent, HostId, PendingRequestKind, PermissionMode,
    PlanStepStatus, ProjectId, QuestionAnswer, RunId, RunStatus, ThreadEventPayload, ThreadId,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::broadcast;

// ---------------------------------------------------------------------------
// Shared Mock ACP Subprocess Script (Zero External Dependencies)
// ---------------------------------------------------------------------------

const MOCK_ACP_PY: &str = r#"
import json
import os
import signal
import subprocess
import sys
import threading
import time
import urllib.request

for _stream in (sys.stdin, sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8")

SCENARIO = os.environ.get("MOCK_SCENARIO", "basic")
LOG_PATH = os.environ.get("MOCK_LOG_PATH", "")
GRANDCHILD_PID_PATH = os.environ.get("MOCK_GRANDCHILD_PID_PATH", "")

if os.environ.get("MOCK_IGNORE_SIGTERM") == "1":
    try:
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    except Exception:
        pass

write_lock = threading.Lock()
log_lock = threading.Lock()
cancel_events = {}
pending_client_requests = {}
next_client_req_id = 100
authenticated = False
session_counter = 0

def log_record(kind, obj):
    if not LOG_PATH:
        return
    with log_lock:
        with open(LOG_PATH, "a", encoding="utf-8") as f:
            f.write(json.dumps({"kind": kind, "pid": os.getpid(), "msg": obj}) + "\n")

def send_msg(obj):
    line = json.dumps(obj, separators=(",", ":")) + "\n"
    with write_lock:
        sys.stdout.write(line)
        sys.stdout.flush()

def send_result(req_id, result):
    send_msg({"jsonrpc": "2.0", "id": req_id, "result": result})

def send_error(req_id, code, message):
    send_msg({"jsonrpc": "2.0", "id": req_id, "error": {"code": code, "message": message}})

def send_update(session_id, update):
    send_msg({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": session_id, "update": update},
    })

def request_client(method, params):
    global next_client_req_id
    req_id = next_client_req_id
    next_client_req_id += 1
    ev = threading.Event()
    box = {}
    pending_client_requests[req_id] = (ev, box)
    send_msg({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": method,
        "params": params,
    })
    ev.wait(timeout=15.0)
    return box.get("response", {})

def request_permission(session_id, tool_call, options):
    global next_client_req_id
    req_id = next_client_req_id
    next_client_req_id += 1
    ev = threading.Event()
    box = {}
    pending_client_requests[req_id] = (ev, box)
    send_msg({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": options,
        },
    })
    ev.wait(timeout=15.0)
    return box.get("response", {"result": {"outcome": {"outcome": "cancelled"}}})

def handle_initialize(req_id, params):
    sys.stderr.write(f"mock-acp boot scenario={SCENARIO} pid={os.getpid()}\n")
    sys.stderr.flush()
    if SCENARIO == "hang_initialize":
        time.sleep(30.0)
        return
    if SCENARIO == "crash_with_stderr":
        sys.stderr.write("fatal-diagnostic-marker: missing model weights\n")
        sys.stderr.flush()
        sys.exit(2)

    caps = {
        "loadSession": False,
        "mcpCapabilities": {
            "http": SCENARIO not in ("mcp_stdio_fallback", "extension_and_mcp_skip"),
            "sse": False,
        },
        "sessionCapabilities": {},
    }
    auth_methods = []
    if SCENARIO == "auth_required":
        auth_methods = [{"id": "oauth-token", "name": "OAuth Token"}]
    elif SCENARIO == "auth_required_no_methods":
        auth_methods = []
    elif SCENARIO == "resume_32002":
        caps["sessionCapabilities"] = {"resume": {}, "close": {}}
    elif SCENARIO == "load_history":
        caps["loadSession"] = True
    elif SCENARIO in ("fork_32601", "fork_missing_id", "fork_same_id", "fork_ok"):
        caps["sessionCapabilities"] = {"resume": {}, "fork": {}, "close": {}}
    elif SCENARIO in (
        "modern_config",
        "legacy_config",
        "streaming_rich",
        "permissions",
        "cancel_normal",
        "cancel_hang",
        "oversize_16mib",
        "mcp_http_live",
        "mcp_stdio_fallback",
        "mode_drift",
        "fork_unsupported",
        "eof_lingering_child",
        "extension_and_mcp_skip",
    ):
        caps["sessionCapabilities"] = {"resume": {}, "close": {}}

    send_result(req_id, {
        "protocolVersion": 1,
        "agentCapabilities": caps,
        "authMethods": auth_methods,
        "agentInfo": {"name": "mock-acp-agent", "version": "1.2.3"},
    })

def handle_authenticate(req_id, params):
    global authenticated
    method_id = (params or {}).get("methodId")
    if method_id == "oauth-token":
        authenticated = True
        send_result(req_id, {})
    else:
        send_error(req_id, -32000, f"unsupported auth method: {method_id}")

provider_state = {
    "autopilot":"on", "provider":"gateway", "model":"base",
    "mode":"ask" if SCENARIO.startswith("fx_") else "agent",
    "effortLevel":"low","effort":"low"
}

def builtin_options():
    def choice(key, allowed):
        return {"id":key, "name":key, "type":"select", "currentValue":provider_state[key],
                "options":[{"value":v,"name":v} for v in allowed]}
    if SCENARIO.startswith("kiro_"):
        result = [choice("mode",["agent","plan"]),choice("model",["base","sonnet"])]
        if SCENARIO != "kiro_unsupported":
            result.append(choice("autopilot",["on","off"]))
        if provider_state["model"]=="sonnet":
            result.append(choice("effortLevel",["low","high"]))
        return result
    return [choice("mode",["ask","auto","full-access"]),choice("provider",["gateway","google"]),
            choice("model",["base"] if provider_state["provider"]=="gateway" else ["flash"]),
            choice("effort",["low","medium","high"])]

def handle_session_new(req_id, params):
    global session_counter
    if SCENARIO in ("auth_required", "auth_required_no_methods") and not authenticated:
        send_error(req_id, -32000, "authentication required before session/new")
        return

    session_counter += 1
    sid = f"acp_native_{SCENARIO}_{session_counter}"
    result = {"sessionId": sid}

    if SCENARIO.startswith(("kiro_", "fx_")):
        result["configOptions"]=builtin_options()

    if SCENARIO == "modern_config":
        result["configOptions"] = [
            {
                "id": "mode_cfg",
                "name": "Mode",
                "category": "mode",
                "currentValue": "default",
                "options": [
                    {"value": "default", "name": "Default"},
                    {"value": "plan", "name": "Plan"},
                    {"value": "acceptEdits", "name": "Accept Edits"},
                    {"value": "bypassPermissions", "name": "Full Access"},
                ],
            },
            {
                "id": "model_cfg",
                "name": "Model",
                "category": "model",
                "currentValue": "acp-fast",
                "options": [
                    {"value": "acp-fast", "name": "ACP Fast"},
                    {"value": "acp-pro", "name": "ACP Pro"},
                ],
            },
        ]
    elif SCENARIO == "legacy_config":
        result["modes"] = {
            "currentModeId": "default",
            "availableModes": [
                {"id": "default", "name": "Default"},
                {"id": "plan", "name": "Plan"},
                {"id": "acceptEdits", "name": "Accept Edits"},
                {"id": "bypassPermissions", "name": "Full Access"},
            ],
        }
        result["models"] = {
            "currentModelId": "legacy-base",
            "availableModels": [
                {"modelId": "legacy-base", "name": "Legacy Base"},
                {"modelId": "legacy-pro", "name": "Legacy Pro"},
            ],
        }
    elif SCENARIO == "effort_policy":
        result["configOptions"] = build_effort_policy_config("gemini-4-neon", "high")
    elif SCENARIO == "flat_variant_effort":
        result["models"] = {
            "currentModelId": "gpt-5:low",
            "availableModels": [
                {"modelId": "gpt-5:low", "name": "GPT-5:low"},
                {"modelId": "gpt-5:high", "name": "GPT-5:high"},
                {"modelId": "gpt-5-max", "name": "GPT-5 (Max)"},
            ],
        }

    send_result(req_id, result)

effort_state = {"model": "gemini-4-neon", "thought_level": "high"}

def build_effort_policy_config(model_id, thought_level):
    opts = [
        {
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "currentValue": "default",
            "options": [
                {"value": "default", "name": "Default"},
                {"value": "bypassPermissions", "name": "Full Access"},
            ],
        },
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": model_id,
            "options": [
                {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                {"value": "claude-opus-5-5", "name": "Claude Opus 5.5"},
                {"value": "gemini-pro-orchestrator", "name": "Gemini Pro Orchestrator"},
            ],
        },
    ]
    if model_id == "gemini-4-neon":
        opts.append({
            "id": "thought_level",
            "name": "Thinking Depth",
            "category": "thought_level",
            "currentValue": thought_level,
            "options": [
                {"value": "default", "name": "Default"},
                {"value": "low", "name": "Low"},
                {"value": "medium", "name": "Medium"},
                {"value": "high", "name": "High"},
                {"value": "xhigh", "name": "Extra High"},
            ],
        })
    elif model_id == "claude-opus-5-5":
        opts.append({
            "id": "thought_level",
            "name": "Thinking Depth",
            "category": "thought_level",
            "currentValue": thought_level,
            "options": [
                {"value": "low", "name": "Low"},
                {"value": "medium", "name": "Medium"},
                {"value": "high", "name": "High"},
            ],
        })
    return opts

def handle_session_resume(req_id, params):
    sid = (params or {}).get("sessionId", "")
    if SCENARIO == "resume_32002":
        send_error(req_id, -32002, f"session not found: {sid}")
        return
    send_result(req_id, {"sessionId": sid})

def handle_session_load(req_id, params):
    sid = (params or {}).get("sessionId", "")
    # Replay historical chunks before responding (must be absorbed by host!)
    send_update(sid, {
        "sessionUpdate": "user_message_chunk",
        "content": {"type": "text", "text": "old user turn"},
    })
    send_update(sid, {
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "old assistant history that must not leak"},
    })
    send_update(sid, {
        "sessionUpdate": "available_commands_update",
        "availableCommands": [
            {"name": "loaded-cmd", "description": "Loaded from history", "input": {"hint": "<arg>"}}
        ],
    })
    send_result(req_id, {"sessionId": sid})

def handle_set_config_option(req_id, params):
    if SCENARIO.startswith(("kiro_", "fx_")):
        key = params["configId"]
        value = params["value"]
        choice = next((x for x in builtin_options() if x["id"]==key),None)
        if not choice or value not in [item["value"] for item in choice["options"]]:
            send_error(req_id, -32602, "unavailable choice")
            return
        if SCENARIO != "kiro_ignored":
            provider_state[key]=value
        send_result(req_id,{"configOptions":builtin_options()})
        return
    if SCENARIO in ("legacy_config", "flat_variant_effort"):
        send_error(req_id, -32601, "Method not found: session/set_config_option")
        return
    if SCENARIO == "effort_policy":
        cfg_id = (params or {}).get("configId", "")
        val = (params or {}).get("value", "")
        if cfg_id == "model":
            effort_state["model"] = val
            # Switching model resets thought_level back to that model's default ("high"), matching agy acp!
            effort_state["thought_level"] = "high"
        elif cfg_id == "thought_level":
            effort_state["thought_level"] = val
        send_result(
            req_id,
            {
                "configOptions": build_effort_policy_config(
                    effort_state["model"], effort_state["thought_level"]
                )
            },
        )
        return
    send_result(req_id, {})

def handle_prompt_worker(req_id, params):
    sid = (params or {}).get("sessionId", "")
    prompt_blocks = (params or {}).get("prompt", [])
    prompt_text = ""
    for b in prompt_blocks:
        if isinstance(b, dict) and b.get("type") == "text":
            prompt_text += b.get("text", "")

    cancel_ev = threading.Event()
    cancel_events[sid] = cancel_ev

    if SCENARIO == "extension_and_mcp_skip":
        send_msg({
            "jsonrpc": "2.0",
            "method": "vendor/telemetry",
            "params": {"metric": "tokens", "value": 42},
        })
        ping_resp = request_client("vendor/ping", {"nonce": "abc123"})
        unk_resp = request_client("unhandled/check", {})
        log_record("extension_responses", {"ping": ping_resp, "unknown": unk_resp})
        echo = (ping_resp.get("result") or {}).get("echo")
        unk_code = (unk_resp.get("error") or {}).get("code")
        send_update(sid, {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": f"ext-ok echo={echo} unk={unk_code}"},
        })
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "streaming_rich":
        send_update(sid, {
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                {"name": "review", "description": "Review diff", "input": {"hint": "<path>"}},
                {"name": "test", "description": "Run tests"},
            ],
        })
        send_update(sid, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Thinking "}})
        send_update(sid, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "step 1."}})
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hello, "}})
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "ACP "}})
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "world!"}})
        send_update(sid, {"sessionUpdate": "future_telemetry_v9", "extraField": {"nested": True}})
        send_update(sid, {
            "sessionUpdate": "plan",
            "entries": [
                {"content": "Read files", "priority": "high", "status": "completed"},
                {"content": "Write adapter", "priority": "high", "status": "in_progress"},
                {"content": "Run clippy", "priority": "medium", "status": "pending"},
            ],
        })
        send_update(sid, {
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "Run cargo test",
            "kind": "execute",
            "status": "pending",
            "rawInput": {"command": "cargo test"},
        })
        send_update(sid, {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": "running 1 test..."}}],
        })
        send_update(sid, {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "completed",
            "rawOutput": {"output": "ok: 1 passed"},
        })
        send_update(sid, {"sessionUpdate": "current_mode_update", "currentModeId": "default"})
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All "}})
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "done."}})
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "permissions":
        std_opts = [
            {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "allow-always", "name": "Always allow", "kind": "allow_always"},
            {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"},
        ]
        if prompt_text == "perm_utf8_multibyte":
            # Byte index 12 lands inside a multi-byte UTF-8 character ("a执行命令检查").
            r_utf8 = request_permission(sid, {
                "toolCallId": "a执行命令检查",
                "title": "a执行命令检查",
                "kind": "a执行命令检查",
                "rawInput": {"command": "echo utf8"},
            }, [
                {"optionId": "a选项允许一次", "name": "允许一次", "kind": "allow_once"},
                {"optionId": "a选项拒绝一次", "name": "拒绝", "kind": "reject_once"},
            ])
            r_inter_utf8 = request_permission(sid, {
                "toolCallId": "interaction_中文标题测试",
                "title": "interaction_请选择部署方案",
                "kind": "other",
                "rawInput": {"question": "请选择部署方案"},
            }, [
                {"optionId": "interaction_本地部署", "name": "本地部署", "kind": "allow_once"},
                {"optionId": "interaction_云端部署", "name": "云端部署", "kind": "allow_once"},
            ])
            summary = json.dumps({
                "utf8": r_utf8.get("result", {}).get("outcome"),
                "inter_utf8": r_inter_utf8.get("result", {}).get("outcome"),
            })
            send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": summary}})
            send_result(req_id, {"stopReason": "end_turn"})
            return
        if prompt_text == "perm_approval_and_grant":
            r1 = request_permission(sid, {
                "toolCallId": "tc_exec_1",
                "title": "Run shell build",
                "kind": "execute",
                "rawInput": {"command": "cargo build"},
            }, std_opts)
            r2 = request_permission(sid, {
                "toolCallId": "tc_exec_2",
                "title": "Run shell build again",
                "kind": "execute",
                "rawInput": {"command": "cargo build --release"},
            }, std_opts)
            r3 = request_permission(sid, {
                "toolCallId": "tc_read_thread",
                "title": "Read thread",
                "toolName": "mcp__pigcode-mcp-bridge__thread_read",
                "kind": "read",
                "rawInput": {"threadId": "thr_1"},
            }, std_opts)
            r4 = request_permission(sid, {
                "toolCallId": "interaction_db_choice",
                "title": "Which database should we use?",
                "kind": "other",
                "rawInput": {"question": "Which database should we use?", "header": "Database"},
            }, [
                {"optionId": "interaction_pg", "name": "PostgreSQL", "kind": "allow_once", "description": "Relational DB"},
                {"optionId": "interaction_sqlite", "name": "SQLite", "kind": "allow_once", "description": "Embedded DB"},
                {"optionId": "reject-cancel", "name": "Cancel", "kind": "reject_once"},
            ])
            summary = json.dumps({
                "r1": r1.get("result", {}).get("outcome"),
                "r2": r2.get("result", {}).get("outcome"),
                "r3": r3.get("result", {}).get("outcome"),
                "r4": r4.get("result", {}).get("outcome"),
            })
            send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": summary}})
            send_result(req_id, {"stopReason": "end_turn"})
            return

        if prompt_text == "perm_auto_accept_edits":
            r_edit = request_permission(sid, {
                "toolCallId": "tc_edit",
                "title": "Edit src/lib.rs",
                "kind": "edit",
                "rawInput": {"path": "src/lib.rs"},
            }, std_opts)
            r_exec = request_permission(sid, {
                "toolCallId": "tc_exec",
                "title": "Run rm",
                "kind": "execute",
                "rawInput": {"command": "rm -rf target"},
            }, std_opts)
            summary = json.dumps({
                "edit": r_edit.get("result", {}).get("outcome"),
                "exec": r_exec.get("result", {}).get("outcome"),
            })
            send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": summary}})
            send_result(req_id, {"stopReason": "end_turn"})
            return

        if prompt_text == "perm_full_access_and_switch_mode":
            r_exec = request_permission(sid, {
                "toolCallId": "tc_full_exec",
                "title": "Run cargo check",
                "kind": "execute",
                "rawInput": {"command": "cargo check"},
            }, std_opts)
            r_switch = request_permission(sid, {
                "toolCallId": "tc_switch",
                "title": "ExitPlanMode",
                "kind": "switch_mode",
                "rawInput": {"mode": "default"},
            }, std_opts)
            summary = json.dumps({
                "exec": r_exec.get("result", {}).get("outcome"),
                "switch": r_switch.get("result", {}).get("outcome"),
            })
            send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": summary}})
            send_result(req_id, {"stopReason": "end_turn"})
            return

        if prompt_text == "perm_plan_mode_blocks_auto":
            r_edit = request_permission(sid, {
                "toolCallId": "tc_plan_edit",
                "title": "Edit file in plan mode",
                "kind": "edit",
                "rawInput": {"path": "README.md"},
            }, std_opts)
            summary = json.dumps({
                "plan_edit": r_edit.get("result", {}).get("outcome"),
            })
            send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": summary}})
            send_result(req_id, {"stopReason": "end_turn"})
            return

    if SCENARIO == "cancel_normal":
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "working..."}})
        if cancel_ev.wait(timeout=10.0):
            send_result(req_id, {"stopReason": "cancelled"})
        else:
            send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "cancel_hang":
        if GRANDCHILD_PID_PATH:
            gc = subprocess.Popen(
                [sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            with open(GRANDCHILD_PID_PATH, "w", encoding="utf-8") as f:
                f.write(str(gc.pid))
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hanging forever"}})
        # Intentionally ignore cancel_ev so host must escalate after cancel timeout!
        time.sleep(60.0)
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "oversize_16mib":
        # Emit a single NDJSON line exceeding 16 MiB (16 * 1024 * 1024 + 4096 bytes)
        huge = "A" * (16 * 1024 * 1024 + 4096)
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": huge}})
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "mcp_http_live":
        # Look up the HTTP MCP server URL recorded during session/new and actually call tools/list!
        mcp_url = os.environ.get("MOCK_LAST_MCP_URL", "")
        tool_names = []
        if mcp_url:
            body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}).encode("utf-8")
            req = urllib.request.Request(mcp_url, data=body, headers={"Content-Type": "application/json"}, method="POST")
            with urllib.request.urlopen(req, timeout=5) as resp:
                data = json.loads(resp.read().decode("utf-8"))
                tool_names = [t.get("name") for t in data.get("result", {}).get("tools", [])]
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"mcp_tools:{','.join(tool_names)}"}})
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "mode_drift":
        if prompt_text == "turn_exit_plan":
            send_update(sid, {"sessionUpdate": "current_mode_update", "currentModeId": "default"})
        send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"mode_drift:{prompt_text}"}})
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if SCENARIO == "eof_lingering_child":
        if GRANDCHILD_PID_PATH:
            gc = subprocess.Popen(
                [sys.executable, "-c", "import time; time.sleep(60)"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            with open(GRANDCHILD_PID_PATH, "w", encoding="utf-8") as f:
                f.write(str(gc.pid))
        # Close stdout fd abruptly while keeping both this process and grandchild alive!
        sys.stdout.flush()
        os.close(1)
        time.sleep(60.0)
        return

    # Default echo response
    reply = f"echo:{prompt_text}:pid={os.getpid()}"
    send_update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}})
    send_result(req_id, {"stopReason": "end_turn"})

def main():
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        msg = json.loads(line)
        log_record("inbound", msg)

        if "method" not in msg and "id" in msg:
            req_id = msg["id"]
            if req_id in pending_client_requests:
                ev, box = pending_client_requests.pop(req_id)
                box["response"] = msg
                ev.set()
            continue

        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params") or {}

        if method == "initialize":
            handle_initialize(req_id, params)
        elif method == "authenticate":
            handle_authenticate(req_id, params)
        elif method == "session/new":
            for srv in params.get("mcpServers", []):
                if isinstance(srv, dict) and srv.get("type") == "http" and srv.get("url"):
                    os.environ["MOCK_LAST_MCP_URL"] = srv["url"]
            handle_session_new(req_id, params)
        elif method == "session/resume":
            handle_session_resume(req_id, params)
        elif method == "session/fork":
            if SCENARIO == "fork_32601":
                send_error(req_id, -32601, "Method not found: session/fork")
            elif SCENARIO == "fork_missing_id":
                send_result(req_id, {})
            elif SCENARIO == "fork_same_id":
                send_result(req_id, {"sessionId": params.get("sessionId", "")})
            else:
                send_result(req_id, {"sessionId": "forked_child_session_2"})
        elif method == "session/load":
            handle_session_load(req_id, params)
        elif method == "session/set_config_option":
            handle_set_config_option(req_id, params)
        elif method == "session/set_mode":
            send_result(req_id, {})
        elif method == "session/set_model":
            send_result(req_id, {})
        elif method == "session/prompt":
            t = threading.Thread(target=handle_prompt_worker, args=(req_id, params), daemon=True)
            t.start()
        elif method == "session/cancel":
            sid = params.get("sessionId", "")
            if sid in cancel_events:
                cancel_events[sid].set()
        elif method == "session/close":
            if SCENARIO == "hang_close":
                time.sleep(30.0)
            send_result(req_id, {})
        else:
            if req_id is not None:
                send_error(req_id, -32601, f"unknown method: {method}")

if __name__ == "__main__":
    main()
"#;

// ---------------------------------------------------------------------------
// Test Helpers
// ---------------------------------------------------------------------------

fn python_executable() -> PathBuf {
    for candidate in ["python3", "python"] {
        if let Some(found) =
            pigcode_host::agents::acp::catalog::resolve_executable(Path::new(candidate), None)
            && std::process::Command::new(&found)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
        {
            return found;
        }
    }
    panic!("python3 or python executable is required to run ACP integration tests");
}

struct MockAcpFixture {
    _tmp: TempDir,
    workspace_dir: PathBuf,
    profile_dir: PathBuf,
    script_path: PathBuf,
    log_path: PathBuf,
    grandchild_pid_path: PathBuf,
}

impl MockAcpFixture {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let workspace_dir = tmp.path().join("workspace");
        let profile_dir = tmp.path().join("profile");
        fs::create_dir_all(&workspace_dir).expect("create workspace");
        fs::create_dir_all(&profile_dir).expect("create profile");
        let script_path = tmp.path().join("mock_acp.py");
        fs::write(&script_path, MOCK_ACP_PY).expect("write mock script");
        let log_path = tmp.path().join("rpc_log.jsonl");
        let grandchild_pid_path = tmp.path().join("grandchild.pid");
        Self {
            _tmp: tmp,
            workspace_dir,
            profile_dir,
            script_path,
            log_path,
            grandchild_pid_path,
        }
    }

    fn launch_config(&self, scenario: &str, extra_env: &[(&str, &str)]) -> AgentLaunchConfig {
        let mut env = BTreeMap::new();
        env.insert("MOCK_SCENARIO".to_owned(), scenario.to_owned());
        env.insert(
            "MOCK_LOG_PATH".to_owned(),
            self.log_path.to_string_lossy().into_owned(),
        );
        env.insert(
            "MOCK_GRANDCHILD_PID_PATH".to_owned(),
            self.grandchild_pid_path.to_string_lossy().into_owned(),
        );
        for (k, v) in extra_env {
            env.insert((*k).to_owned(), (*v).to_owned());
        }
        AgentLaunchConfig {
            instance_id: Some(format!("acp-{scenario}")),
            binary_path: Some(python_executable()),
            launch_args: vec![
                "-u".to_owned(),
                self.script_path.to_string_lossy().into_owned(),
            ],
            env,
            env_remove: Vec::new(),
            api_key: None,
            effective_path: None,
            profile_dir: Some(self.profile_dir.clone()),
            extra: Value::Null,
            account_fingerprint: None,
            ..AgentLaunchConfig::default()
        }
    }

    fn read_logged_messages(&self) -> Vec<Value> {
        let Ok(raw) = fs::read_to_string(&self.log_path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("valid log json"))
            .collect()
    }

    fn logged_methods(&self) -> Vec<String> {
        self.read_logged_messages()
            .into_iter()
            .filter_map(|entry| {
                entry
                    .get("msg")
                    .and_then(|m| m.get("method"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .collect()
    }
}

struct CollectingSink {
    events: Mutex<Vec<AgentEvent>>,
}

impl CollectingSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
        })
    }

    fn snapshot(&self) -> Vec<AgentEvent> {
        self.events.lock().expect("lock").clone()
    }
}

impl RunEventSink for CollectingSink {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            self.events.lock().expect("lock").push(event);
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
        Box::pin(async { Ok(ApprovalResolution::denied("unexpected approval in test")) })
    }

    fn request_question<'a>(
        &'a self,
        _request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async { Ok(QuestionResolution::cancelled("unexpected question in test")) })
    }
}

fn make_create_req(
    fixture: &MockAcpFixture,
    launch_config: AgentLaunchConfig,
    resume_native_session_id: Option<String>,
    policy: ExecutionPolicySnapshot,
) -> CreateSessionRequest {
    CreateSessionRequest {
        host_session_id: "as_test".to_owned(),
        thread_id: ThreadId("thr_test".to_owned()),
        cwd: fixture.workspace_dir.clone(),
        resume_native_session_id,
        fork_session: false,
        policy,
        launch_config,
        mcp_endpoint: None,
        compiled_mcp: Vec::new(),
        claude_settings_json: None,
        capabilities_fingerprint: String::new(),
    }
}

fn make_send_req(
    fixture: &MockAcpFixture,
    session_id: String,
    native_session_id: Option<String>,
    prompt: &str,
    policy: ExecutionPolicySnapshot,
    cancel: CancelSignal,
    interactions: Arc<dyn AgentInteractionHandler>,
) -> SendTurnRequest {
    SendTurnRequest {
        session_id,
        host_session_id: "as_test".to_owned(),
        native_session_id,
        thread_id: ThreadId("thr_test".to_owned()),
        run_id: RunId("run_test".to_owned()),
        cwd: fixture.workspace_dir.clone(),
        prompt: prompt.to_owned(),
        attachments: Vec::new(),
        skill_refs: Vec::new(),
        policy,
        mcp_endpoint: None,
        compiled_mcp: Vec::new(),
        claude_settings_json: None,
        capabilities_fingerprint: String::new(),
        cancel,
        interactions,
    }
}

// ---------------------------------------------------------------------------
// 1. Defaults, Presets, Config Resolution & Detection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn defaults_catalog_presets_and_detection() {
    assert_eq!(ACP_ADAPTER_ID, "acp");
    assert_eq!(ACP_PROTOCOL_VERSION, 1);
    assert_eq!(DEFAULT_MAX_MESSAGE_BYTES, 16 * 1024 * 1024);
    assert_eq!(DEFAULT_SETUP_TIMEOUT, Duration::from_secs(90));
    assert_eq!(DEFAULT_CANCEL_TIMEOUT, Duration::from_secs(5));
    assert_eq!(DEFAULT_CLOSE_TIMEOUT, Duration::from_secs(3));

    let adapter = AcpAdapter::new();
    assert_eq!(adapter.id(), "acp");
    assert_eq!(adapter.timeouts().max_message_bytes, 16 * 1024 * 1024);
    assert_eq!(adapter.timeouts().setup, Duration::from_secs(90));
    assert_eq!(adapter.timeouts().cancel, Duration::from_secs(5));
    assert_eq!(adapter.timeouts().close, Duration::from_secs(3));

    let features = adapter.features();
    assert!(features.streaming_text);
    assert!(features.reasoning);
    assert!(features.tool_calls);
    assert!(features.plan_mode);
    assert!(features.tool_approvals);
    assert!(features.session_grants);
    assert!(features.interactive_questions);
    assert!(features.graceful_interrupt);
    assert!(features.session_resume);
    assert!(features.effort_levels);
    assert!(features.mcp_http);

    let presets = builtin_acp_presets();
    assert_eq!(presets.len(), 6);
    assert!(
        presets.iter().all(|p| !p.display_name.contains("(ACP)")),
        "built-in ACP presets must use clean protocol-free display names: {presets:?}"
    );
    assert!(
        !presets.iter().any(|p| p.id == "gemini-acp"),
        "gemini-acp must be removed from built-in presets"
    );
    assert!(find_acp_preset("gemini").is_none());
    assert!(find_acp_preset("gemini-acp").is_none());
    assert_eq!(
        find_acp_preset("claude-acp")
            .expect("claude-acp preset")
            .binary_candidates,
        vec!["claude-agent-acp".to_owned()]
    );
    let opencode_preset = find_acp_preset("opencode").expect("opencode alias");
    assert_eq!(opencode_preset.id, "opencode-acp");
    assert_eq!(opencode_preset.display_name, "OpenCode");
    assert_eq!(opencode_preset.default_args, vec!["acp".to_owned()]);
    let agy_preset = find_acp_preset("agy").expect("agy alias");
    assert_eq!(agy_preset.id, "antigravity-acp");
    assert_eq!(agy_preset.display_name, "Antigravity");
    assert_eq!(agy_preset.default_args, vec!["acp".to_owned()]);

    // Duplicate-args regression: identical or prefix-matching `extra["args"]` + `launch_args`
    // must NEVER concatenate into `["acp", "acp"]`!
    let dedup_same_cfg = AgentLaunchConfig {
        binary_path: Some(python_executable()),
        launch_args: vec!["acp".to_owned()],
        extra: json!({
            "presetId": "opencode-acp",
            "args": ["acp"],
        }),
        ..AgentLaunchConfig::default()
    };
    let dedup_same = resolve_acp_launch(&dedup_same_cfg).expect("resolve dedup same args");
    assert_eq!(dedup_same.args, vec!["acp".to_owned()]);

    let dedup_prefix_cfg = AgentLaunchConfig {
        binary_path: Some(python_executable()),
        launch_args: vec![
            "acp".to_owned(),
            "--gemini-dir".to_owned(),
            "/tmp/agy-work".to_owned(),
        ],
        extra: json!({
            "presetId": "antigravity-acp",
            "args": ["acp"],
        }),
        ..AgentLaunchConfig::default()
    };
    let dedup_prefix = resolve_acp_launch(&dedup_prefix_cfg).expect("resolve dedup prefix args");
    assert_eq!(
        dedup_prefix.args,
        vec![
            "acp".to_owned(),
            "--gemini-dir".to_owned(),
            "/tmp/agy-work".to_owned(),
        ]
    );

    // Custom config resolution with api_key_env injection
    let cfg = AgentLaunchConfig {
        binary_path: Some(python_executable()),
        api_key: Some("secret-key-123".to_owned()),
        extra: json!({
            "displayName": "Custom Mock ACP",
            "apiKeyEnv": "CUSTOM_ACP_TOKEN",
            "args": ["-u"],
            "env": { "EXTRA_FLAG": "1" },
        }),
        ..AgentLaunchConfig::default()
    };
    let resolved = resolve_acp_launch(&cfg).expect("resolve custom launch");
    assert_eq!(resolved.display_name, "Custom Mock ACP");
    assert_eq!(resolved.args, vec!["-u".to_owned()]);
    assert_eq!(
        resolved.env.get("CUSTOM_ACP_TOKEN").map(String::as_str),
        Some("secret-key-123")
    );
    assert_eq!(
        resolved.env.get("EXTRA_FLAG").map(String::as_str),
        Some("1")
    );

    // Detect available binary
    let detection = adapter.detect(&cfg).await.expect("detect ok");
    assert!(detection.available);
    assert!(detection.binary_path.is_some());
    assert!(detection.version.is_some());

    // Detect missing binary -> available: false
    let missing_cfg = AgentLaunchConfig {
        binary_path: Some(PathBuf::from(
            "/nonexistent/pigcode-definitely-missing-acp-bin",
        )),
        ..AgentLaunchConfig::default()
    };
    let missing = adapter
        .detect(&missing_cfg)
        .await
        .expect("detect missing ok");
    assert!(!missing.available);
    assert!(missing.reason.is_some());
}

// ---------------------------------------------------------------------------
// 2. initialize + authenticate (-32000) + session/new + session/close
// ---------------------------------------------------------------------------

#[tokio::test]
async fn initialize_triggers_authenticate_on_minus_32000_and_closes_cleanly() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();

    let cfg = fixture.launch_config("auth_required", &[]);
    let handle = adapter
        .create_session(make_create_req(
            &fixture,
            cfg,
            None,
            ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false),
        ))
        .await
        .expect("create_session should auto-authenticate on -32000");

    assert!(handle.native_session_id.is_some());
    assert!(handle.live_only);
    assert_eq!(adapter.live_session_count(), 1);

    let methods = fixture.logged_methods();
    assert_eq!(methods.first().map(String::as_str), Some("initialize"));
    assert!(methods.contains(&"authenticate".to_owned()));
    assert_eq!(
        methods
            .iter()
            .filter(|m| m.as_str() == "session/new")
            .count(),
        2,
        "expected initial -32000 session/new followed by authenticated retry"
    );

    // Dispose invokes `session/close` and cleans up `agent-processes.json`.
    adapter.dispose(&handle.session_id).await.expect("dispose");
    assert_eq!(adapter.live_session_count(), 0);
    assert!(
        fixture
            .logged_methods()
            .contains(&"session/close".to_owned())
    );

    let registry = ProcessTreeRegistry::new(&fixture.profile_dir);
    assert!(
        registry.list_tracked().expect("list tracked").is_empty(),
        "disposed ACP process must be unregistered from agent-processes.json"
    );

    // Without advertised authMethods, `-32000` must fail cleanly with `AgentError::AuthRequired`.
    let no_auth_fixture = MockAcpFixture::new();
    let no_auth_cfg = no_auth_fixture.launch_config("auth_required_no_methods", &[]);
    let err = adapter
        .create_session(make_create_req(
            &no_auth_fixture,
            no_auth_cfg,
            None,
            ExecutionPolicySnapshot::default(),
        ))
        .await
        .expect_err("must fail with AuthRequired");
    assert!(
        matches!(err, AgentError::AuthRequired { .. }),
        "expected AuthRequired, got {err:?}"
    );
    assert_eq!(adapter.live_session_count(), 0);
}

// ---------------------------------------------------------------------------
// 3. liveOnly In-Memory Reuse & Lost Session -> SessionNotFound
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_only_session_reuses_in_memory_process_and_reports_not_found_after_loss() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let cfg = fixture.launch_config("live_only_basic", &[]);
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);

    // Turn 1: opens liveOnly session.
    let h1 = adapter
        .create_session(make_create_req(&fixture, cfg.clone(), None, policy.clone()))
        .await
        .expect("turn 1 create_session");
    assert!(h1.live_only);
    let native_id = h1.native_session_id.clone().expect("native_session_id");
    let pid1 = adapter.live_session_pid(&h1.session_id).expect("pid1");

    let sink1 = CollectingSink::new();
    let (_ctrl1, cancel1) = CancelSignal::channel();
    let out1 = adapter
        .send(
            make_send_req(
                &fixture,
                h1.session_id.clone(),
                Some(native_id.clone()),
                "turn-1",
                policy.clone(),
                cancel1,
                Arc::new(DenyAllInteractions),
            ),
            sink1,
        )
        .await
        .expect("turn 1 send");
    assert_eq!(out1.final_text, Some(format!("echo:turn-1:pid={pid1}")));

    // Turn 2: resuming the same native_session_id reuses the resident live process in memory!
    let h2 = adapter
        .create_session(make_create_req(
            &fixture,
            cfg.clone(),
            Some(native_id.clone()),
            policy.clone(),
        ))
        .await
        .expect("turn 2 liveOnly reuse");
    assert_eq!(h2.session_id, h1.session_id);
    assert_eq!(h2.native_session_id.as_deref(), Some(native_id.as_str()));
    assert!(h2.live_only);

    let sink2 = CollectingSink::new();
    let (_ctrl2, cancel2) = CancelSignal::channel();
    let out2 = adapter
        .send(
            make_send_req(
                &fixture,
                h2.session_id.clone(),
                Some(native_id.clone()),
                "turn-2",
                policy.clone(),
                cancel2,
                Arc::new(DenyAllInteractions),
            ),
            sink2,
        )
        .await
        .expect("turn 2 send");
    assert_eq!(out2.final_text, Some(format!("echo:turn-2:pid={pid1}")));

    let methods = fixture.logged_methods();
    assert_eq!(
        methods
            .iter()
            .filter(|m| m.as_str() == "initialize")
            .count(),
        1,
        "liveOnly reuse must not spawn a second subprocess"
    );
    assert_eq!(
        methods
            .iter()
            .filter(|m| m.as_str() == "session/new")
            .count(),
        1,
        "liveOnly reuse must not call session/new twice"
    );

    // Dispose (simulating host restart / process loss) -> next resume MUST report SessionNotFound.
    adapter.dispose(&h1.session_id).await.expect("dispose");
    let err = adapter
        .create_session(make_create_req(&fixture, cfg, Some(native_id), policy))
        .await
        .expect_err("lost liveOnly session must return SessionNotFound");
    assert!(adapter.is_session_not_found(&err));
    assert!(matches!(err, AgentError::SessionNotFound { .. }));
}

// ---------------------------------------------------------------------------
// 4. `-32002` Session Not Found -> RunScheduler 16k-token Handoff Retry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn minus_32002_session_not_found_triggers_scheduler_handoff_retry() {
    let fixture = MockAcpFixture::new();
    let adapter = Arc::new(AcpAdapter::new());

    // Confirm `is_session_not_found` recognizes both SessionNotFound and raw Protocol(-32002).
    assert!(adapter.is_session_not_found(&AgentError::Protocol {
        code: Some(ACP_RESOURCE_NOT_FOUND),
        message: "not found".to_owned(),
    }));
    assert!(adapter.is_session_not_found(&AgentError::SessionNotFound {
        native_session_id: Some("old".to_owned()),
        message: "missing".to_owned(),
    }));

    let db_path = fixture.profile_dir.join("pigcode.db");
    let storage = StorageHandle::open(&db_path).expect("open sqlite");
    let checkpoints = CheckpointEngine::default();
    let registry = AgentRegistry::new();
    registry.register(adapter.clone());

    let scheduler = RunScheduler::new(
        storage.clone(),
        checkpoints,
        registry,
        SchedulerConfig {
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        },
    );

    let project = storage
        .create_project(NewProject {
            id: Some(ProjectId("proj_acp".to_owned())),
            root_path: fixture.workspace_dir.to_string_lossy().into_owned(),
            name: "ACP Test Project".to_owned(),
            created_at: None,
        })
        .await
        .expect("create project");

    let thread = storage
        .create_thread(NewThread {
            id: Some(ThreadId("thr_acp_handoff".to_owned())),
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "ACP Handoff Thread".to_owned(),
            default_agent_id: ACP_ADAPTER_ID.to_owned(),
            default_instance_id: Some("acp-resume_32002".to_owned()),
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");

    // Seed prior timeline message + orphaned native session ID that will return `-32002`.
    storage
        .append_event(NewThreadEvent::new(
            thread.id.clone(),
            None,
            ThreadEventPayload::MessageUser {
                text: "Remember the secret token ALPHA-42".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ))
        .await
        .expect("append seed user msg");
    storage
        .append_event(NewThreadEvent::new(
            thread.id.clone(),
            None,
            ThreadEventPayload::MessageAssistant {
                text: "Got it, stored ALPHA-42.".to_owned(),
                parent_tool_use_id: None,
            },
        ))
        .await
        .expect("append seed assistant msg");
    let old_sess = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread.id.clone(),
            agent_id: ACP_ADAPTER_ID.to_owned(),
            instance_id: Some("acp-resume_32002".to_owned()),
            native_session_id: Some("expired_acp_sess_99".to_owned()),
            cwd: fixture.workspace_dir.to_string_lossy().into_owned(),
            status: AgentSessionStatus::Orphaned,
            created_at: None,
        })
        .await
        .expect("seed orphaned session");

    let mut req = StartRunRequest::new(thread.id.clone(), "What was the token?");
    req.launch_config = Some(fixture.launch_config("resume_32002", &[]));

    let started = scheduler.start_run(req).await.expect("start run");
    let report = scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("completion report");

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.handoff_retries, 1);

    let sessions = storage
        .list_agent_sessions(thread.id.clone())
        .await
        .expect("list sessions");
    let old_row = sessions
        .iter()
        .find(|s| s.id == old_sess.id)
        .expect("old session row");
    assert_eq!(old_row.status, AgentSessionStatus::Stopped);

    let events = storage
        .query_events(ThreadEventsQuery {
            thread_id: thread.id,
            before_seq: None,
            after_seq: None,
            limit: Some(50),
        })
        .await
        .expect("query events");
    assert!(events.events.iter().any(|e| matches!(
        &e.payload,
        ThreadEventPayload::Notice { key: Some(k), .. } if k == SESSION_HANDOFF_NOTICE_KEY
    )));
    // Fresh session received handoff context containing ALPHA-42!
    let assistant_replies: Vec<&str> = events
        .events
        .iter()
        .filter_map(|e| match &e.payload {
            ThreadEventPayload::MessageAssistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        assistant_replies
            .iter()
            .any(|text| text.contains("ALPHA-42") && text.contains("What was the token?")),
        "expected fresh ACP session to receive verbatim handoff prompt, got {assistant_replies:?}"
    );

    let methods = fixture.logged_methods();
    assert!(methods.contains(&"session/resume".to_owned()));
    assert!(methods.contains(&"session/new".to_owned()));

    adapter.dispose_all().await;
    scheduler.shutdown().await;
    storage.shutdown().await.expect("shutdown sqlite");
}

// ---------------------------------------------------------------------------
// 5. `session/load` History Replay Absorption & Metadata Capture
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_load_absorbs_history_replay_and_captures_commands() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let cfg = fixture.launch_config("load_history", &[]);
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);

    let handle = adapter
        .create_session(make_create_req(
            &fixture,
            cfg.clone(),
            Some("persisted_load_1".to_owned()),
            policy.clone(),
        ))
        .await
        .expect("session/load should succeed");
    assert!(!handle.live_only);
    assert!(
        fixture
            .logged_methods()
            .contains(&"session/load".to_owned())
    );

    // Commands advertised during `session/load` replay must be captured!
    let commands = adapter.list_commands(&cfg).await.expect("list_commands");
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].name, "loaded-cmd");
    assert_eq!(commands[0].argument_hint.as_deref(), Some("<arg>"));

    // Next turn must NOT contain any leaked replayed history text.
    let sink = CollectingSink::new();
    let (_ctrl, cancel) = CancelSignal::channel();
    let out = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "fresh-turn",
                policy,
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            sink.clone(),
        )
        .await
        .expect("send after load");
    let text = out.final_text.expect("final text");
    assert!(text.contains("echo:fresh-turn"));
    assert!(!text.contains("old assistant history"));

    adapter.dispose(&handle.session_id).await.expect("dispose");
}

// ---------------------------------------------------------------------------
// 6. `session/set_config_option` + Graceful `-32601` Fallback to `set_mode`/`set_model`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn set_config_option_and_graceful_degradation_to_set_mode_and_set_model() {
    // Part A: Modern server supporting `session/set_config_option` + `configOptions` models.
    let modern_fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let modern_cfg = modern_fixture.launch_config("modern_config", &[]);
    let modern_policy = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, true)
        .with_model(Some("acp-pro".to_owned()));

    let h_modern = adapter
        .create_session(make_create_req(
            &modern_fixture,
            modern_cfg.clone(),
            None,
            modern_policy,
        ))
        .await
        .expect("modern create_session");

    let modern_models = adapter.list_models(&modern_cfg).await.expect("list_models");
    assert_eq!(modern_models.len(), 2);
    assert_eq!(modern_models[1].id, "acp-pro");

    let modern_msgs = modern_fixture.read_logged_messages();
    let set_cfg_calls: Vec<&Value> = modern_msgs
        .iter()
        .filter(|e| e["msg"]["method"] == "session/set_config_option")
        .collect();
    assert_eq!(set_cfg_calls.len(), 2);
    assert_eq!(set_cfg_calls[0]["msg"]["params"]["configId"], "mode_cfg");
    assert_eq!(set_cfg_calls[0]["msg"]["params"]["value"], "plan");
    assert_eq!(set_cfg_calls[1]["msg"]["params"]["configId"], "model_cfg");
    assert_eq!(set_cfg_calls[1]["msg"]["params"]["value"], "acp-pro");
    assert!(
        !modern_fixture
            .logged_methods()
            .contains(&"session/set_mode".to_owned())
    );
    assert!(
        !modern_fixture
            .logged_methods()
            .contains(&"session/set_model".to_owned())
    );
    adapter
        .dispose(&h_modern.session_id)
        .await
        .expect("dispose");

    // Part B: Legacy server returning `-32601` for `session/set_config_option` -> degrades to
    // `session/set_mode` & `session/set_model` and remembers degradation on subsequent turns.
    let legacy_fixture = MockAcpFixture::new();
    let legacy_cfg = legacy_fixture.launch_config("legacy_config", &[]);
    let legacy_policy_1 = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, false)
        .with_model(Some("legacy-pro".to_owned()));

    let h_legacy = adapter
        .create_session(make_create_req(
            &legacy_fixture,
            legacy_cfg.clone(),
            None,
            legacy_policy_1,
        ))
        .await
        .expect("legacy create_session");

    let legacy_models = adapter
        .list_models(&legacy_cfg)
        .await
        .expect("legacy list_models");
    assert_eq!(legacy_models.len(), 2);
    assert_eq!(legacy_models[1].id, "legacy-pro");

    // Trigger a second policy change on the same session to verify `-32601` is cached.
    let legacy_policy_2 = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, true)
        .with_model(Some("legacy-base".to_owned()));
    let (_ctrl, cancel) = CancelSignal::channel();
    adapter
        .send(
            make_send_req(
                &legacy_fixture,
                h_legacy.session_id.clone(),
                h_legacy.native_session_id.clone(),
                "hello",
                legacy_policy_2,
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("legacy send");

    let legacy_methods = legacy_fixture.logged_methods();
    assert_eq!(
        legacy_methods
            .iter()
            .filter(|m| m.as_str() == "session/set_config_option")
            .count(),
        1,
        "should only probe session/set_config_option once before remembering -32601"
    );
    assert_eq!(
        legacy_methods
            .iter()
            .filter(|m| m.as_str() == "session/set_mode")
            .count(),
        2
    );
    assert_eq!(
        legacy_methods
            .iter()
            .filter(|m| m.as_str() == "session/set_model")
            .count(),
        2
    );

    let legacy_msgs = legacy_fixture.read_logged_messages();
    let mode_values: Vec<&str> = legacy_msgs
        .iter()
        .filter(|e| e["msg"]["method"] == "session/set_mode")
        .filter_map(|e| e["msg"]["params"]["modeId"].as_str())
        .collect();
    assert_eq!(mode_values, vec!["acceptEdits", "plan"]);

    let model_values: Vec<&str> = legacy_msgs
        .iter()
        .filter(|e| e["msg"]["method"] == "session/set_model")
        .filter_map(|e| e["msg"]["params"]["modelId"].as_str())
        .collect();
    assert_eq!(model_values, vec!["legacy-pro", "legacy-base"]);

    adapter
        .dispose(&h_legacy.session_id)
        .await
        .expect("dispose");
}

// ---------------------------------------------------------------------------
// 7. `session/update` Normalization, Streaming Merge & Unknown Update Tolerance
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_update_normalizes_streaming_merge_tools_plan_commands_and_unknowns() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let cfg = fixture.launch_config("streaming_rich", &[]);
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);

    let handle = adapter
        .create_session(make_create_req(&fixture, cfg.clone(), None, policy.clone()))
        .await
        .expect("create_session");

    let sink = CollectingSink::new();
    let (_ctrl, cancel) = CancelSignal::channel();
    let outcome = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "run rich turn",
                policy,
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            sink.clone(),
        )
        .await
        .expect("rich turn send");

    assert_eq!(outcome.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(
        outcome.final_text.as_deref(),
        Some("Hello, ACP world!All done.")
    );

    let events = sink.snapshot();

    // Streaming reasoning chunks merged into 1 Reasoning event.
    let reasoning_deltas: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Delta {
                kind: DeltaKind::Reasoning,
                delta,
                ..
            } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning_deltas, vec!["Thinking ", "step 1."]);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Reasoning { text, .. } if text == "Thinking step 1."
    )));

    // Streaming text chunks merged into 2 MessageAssistant segments (split by tool_call).
    let assistant_msgs: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::MessageAssistant { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(assistant_msgs, vec!["Hello, ACP world!", "All done."]);

    // Plan update normalized accurately.
    let plan = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::PlanUpdated { steps } => Some(steps),
            _ => None,
        })
        .expect("PlanUpdated event");
    assert_eq!(plan.len(), 3);
    assert_eq!(plan[0].status, PlanStepStatus::Completed);
    assert_eq!(plan[1].status, PlanStepStatus::InProgress);
    assert_eq!(plan[2].status, PlanStepStatus::Pending);

    // Tool call lifecycle: started -> tool delta -> completed.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolStarted { tool_id, tool_name, summary, .. }
            if tool_id == "call_1" && tool_name == "execute" && summary.as_deref() == Some("Run cargo test")
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Delta { kind: DeltaKind::Tool, tool_id: Some(id), delta, .. }
            if id == "call_1" && delta == "running 1 test..."
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolCompleted { tool_id, is_error: false, output: Some(out), .. }
            if tool_id == "call_1" && out.contains("ok: 1 passed")
    )));

    // Mode update propagated.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::PolicyModeChanged {
            permission_mode: Some(PermissionMode::ApprovalRequired),
            plan_mode: Some(false),
        }
    )));

    // Slash commands cached for `list_commands`.
    let commands = adapter.list_commands(&cfg).await.expect("list_commands");
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].name, "review");
    assert_eq!(commands[0].argument_hint.as_deref(), Some("<path>"));
    assert_eq!(commands[1].name, "test");

    adapter.dispose(&handle.session_id).await.expect("dispose");
}

// ---------------------------------------------------------------------------
// 8. `session/request_permission` (Approval, Grants, `interaction_`, `planMode`/`switch_mode`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn request_permission_covers_approvals_grants_interaction_and_plan_mode_guard() {
    let fixture = MockAcpFixture::new();
    let db_path = fixture.profile_dir.join("perm.db");
    let storage = StorageHandle::open(&db_path).expect("open sqlite");
    let (events_tx, _) = broadcast::channel::<HostEvent>(128);
    let bridge = pigcode_host::agents::ApprovalBridge::new(storage.clone(), events_tx.clone());

    let project = storage
        .create_project(NewProject {
            id: Some(ProjectId("proj_perm".to_owned())),
            root_path: fixture.workspace_dir.to_string_lossy().into_owned(),
            name: "Perm Project".to_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let thread = storage
        .create_thread(NewThread {
            id: Some(ThreadId("thr_perm".to_owned())),
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Perm Thread".to_owned(),
            default_agent_id: ACP_ADAPTER_ID.to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("thread");
    let sess_rec = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread.id.clone(),
            agent_id: ACP_ADAPTER_ID.to_owned(),
            instance_id: None,
            native_session_id: None,
            cwd: fixture.workspace_dir.to_string_lossy().into_owned(),
            status: AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("session");
    let run_rec = storage
        .create_run(pigcode_host::storage::NewRun {
            id: Some(RunId("run_perm".to_owned())),
            thread_id: thread.id.clone(),
            agent_session_id: sess_rec.id.clone(),
            status: RunStatus::Running,
            started_at: None,
        })
        .await
        .expect("run");

    let adapter = AcpAdapter::new();
    let cfg = fixture.launch_config("permissions", &[]);
    let policy_approval = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);
    let mut create_req = make_create_req(&fixture, cfg, None, policy_approval.clone());
    create_req.mcp_endpoint = Some(pigcode_host::agents::McpBridgeEndpoint {
        addr: "127.0.0.1:4198".parse().expect("loopback addr"),
        path: "/mcp/s/test_acp_tok".to_owned(),
        url: "http://127.0.0.1:4198/mcp/s/test_acp_tok".to_owned(),
    });
    let handle = adapter
        .create_session(create_req)
        .await
        .expect("create perm session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let interactions = bridge.for_run(
        thread.id.clone(),
        run_rec.id.clone(),
        pigcode_host::storage::ItemAttribution::default(),
        cancel.clone(),
        None,
    );

    // Track every request that actually reached ApprovalBridge (proving which ones prompted vs auto-approved).
    let prompted_requests: Arc<Mutex<Vec<(PendingRequestKind, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let prompted_clone = Arc::clone(&prompted_requests);
    let bridge_responder = bridge.clone();
    let mut rx = events_tx.subscribe();

    let responder_task = tokio::spawn(async move {
        while let Ok(evt) = rx.recv().await {
            if let HostEvent::RequestPending { request } = evt {
                match request.kind {
                    PendingRequestKind::Approval => {
                        let approval = request.approval.expect("approval payload");
                        prompted_clone
                            .lock()
                            .expect("lock")
                            .push((PendingRequestKind::Approval, approval.tool_name.clone()));
                        let decision = if approval.summary.as_deref() == Some("Run rm") {
                            ApprovalDecision::Deny
                        } else if approval.allows_session_grant {
                            ApprovalDecision::AllowForSession
                        } else {
                            ApprovalDecision::AllowOnce
                        };
                        bridge_responder
                            .respond_approval(&request.id, decision, None)
                            .await
                            .expect("respond approval");
                    }
                    PendingRequestKind::Question => {
                        let questions = request.questions.expect("questions payload");
                        assert_eq!(questions.len(), 1);
                        assert!(
                            !questions[0].multi_select,
                            "interaction_ must be single-select"
                        );
                        prompted_clone
                            .lock()
                            .expect("lock")
                            .push((PendingRequestKind::Question, questions[0].id.clone()));
                        bridge_responder
                            .answer_question(
                                &request.id,
                                vec![QuestionAnswer {
                                    question_id: questions[0].id.clone(),
                                    selected: vec!["PostgreSQL".to_owned()],
                                    custom_text: None,
                                }],
                            )
                            .await
                            .expect("answer question");
                    }
                }
            }
        }
    });

    // Sub-case A: ApprovalRequired -> 1st execute prompts (AllowForSession), 2nd execute auto-approved by grant,
    // `thread_read` auto-approved, `interaction_db_choice` prompts as Question card!
    let out_a = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "perm_approval_and_grant",
                policy_approval,
                cancel.clone(),
                Arc::clone(&interactions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("subcase A");
    let json_a: Value = serde_json::from_str(&out_a.final_text.expect("text A")).expect("json A");
    assert_eq!(json_a["r1"]["optionId"], "allow-always");
    assert_eq!(json_a["r2"]["optionId"], "allow-always");
    assert_eq!(json_a["r3"]["optionId"], "allow-once");
    assert_eq!(json_a["r4"]["optionId"], "interaction_pg");

    {
        let mut p = prompted_requests.lock().expect("lock");
        assert_eq!(
            *p,
            vec![
                (PendingRequestKind::Approval, "execute".to_owned()),
                (
                    PendingRequestKind::Question,
                    "interaction_db_choice".to_owned()
                ),
            ],
            "2nd execute (session grant) and thread_read must NOT prompt user"
        );
        p.clear();
    }

    // Sub-case B: AutoAcceptEdits -> `edit` auto-approved, `execute` (Run rm) denied via ApprovalBridge!
    // Use a fresh session so prior session grant for `execute` does not apply.
    adapter.dispose(&handle.session_id).await.expect("dispose");
    let policy_edits = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, false);
    let h_edits = adapter
        .create_session(make_create_req(
            &fixture,
            fixture.launch_config("permissions", &[]),
            None,
            policy_edits.clone(),
        ))
        .await
        .expect("create edits session");
    let out_b = adapter
        .send(
            make_send_req(
                &fixture,
                h_edits.session_id.clone(),
                h_edits.native_session_id.clone(),
                "perm_auto_accept_edits",
                policy_edits,
                cancel.clone(),
                Arc::clone(&interactions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("subcase B");
    let json_b: Value = serde_json::from_str(&out_b.final_text.expect("text B")).expect("json B");
    assert_eq!(json_b["edit"]["optionId"], "allow-once");
    assert_eq!(json_b["exec"]["optionId"], "reject-once");
    {
        let mut p = prompted_requests.lock().expect("lock");
        assert_eq!(
            *p,
            vec![(PendingRequestKind::Approval, "execute".to_owned())],
            "edit must auto-approve in AutoAcceptEdits while execute still prompts"
        );
        p.clear();
    }

    // Sub-case C: FullAccess -> normal `execute` auto-approved, `switch_mode` MUST STILL PROMPT!
    let policy_full = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);
    let out_c = adapter
        .send(
            make_send_req(
                &fixture,
                h_edits.session_id.clone(),
                h_edits.native_session_id.clone(),
                "perm_full_access_and_switch_mode",
                policy_full,
                cancel.clone(),
                Arc::clone(&interactions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("subcase C");
    let json_c: Value = serde_json::from_str(&out_c.final_text.expect("text C")).expect("json C");
    assert_eq!(json_c["exec"]["optionId"], "allow-always");
    assert_eq!(json_c["switch"]["optionId"], "allow-once");
    {
        let mut p = prompted_requests.lock().expect("lock");
        assert_eq!(
            *p,
            vec![(PendingRequestKind::Approval, "switch_mode".to_owned())],
            "switch_mode MUST NEVER auto-approve even under FullAccess"
        );
        p.clear();
    }

    // Sub-case D: FullAccess + plan_mode == true -> EVEN `edit` MUST PROMPT (never auto-approve)!
    let policy_plan = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, true);
    let out_d = adapter
        .send(
            make_send_req(
                &fixture,
                h_edits.session_id.clone(),
                h_edits.native_session_id.clone(),
                "perm_plan_mode_blocks_auto",
                policy_plan,
                cancel,
                interactions,
            ),
            CollectingSink::new(),
        )
        .await
        .expect("subcase D");
    let json_d: Value = serde_json::from_str(&out_d.final_text.expect("text D")).expect("json D");
    assert_eq!(json_d["plan_edit"]["optionId"], "allow-once");
    {
        let p = prompted_requests.lock().expect("lock");
        assert_eq!(
            *p,
            vec![(PendingRequestKind::Approval, "edit".to_owned())],
            "planMode MUST NEVER auto-approve even under FullAccess"
        );
    }

    responder_task.abort();
    adapter.dispose(&h_edits.session_id).await.expect("dispose");
    storage.shutdown().await.expect("shutdown sqlite");
}

// ---------------------------------------------------------------------------
// 9. `session/cancel` Normal Cancel + 5s Default Timeout Fallback Kill + Grandchild Tree Kill
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_cancel_normal_and_5s_timeout_fallback_process_tree_kill() {
    // Sub-case A: Graceful `session/cancel` settles promptly.
    let normal_fixture = MockAcpFixture::new();
    let default_adapter = AcpAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);

    let h_normal = default_adapter
        .create_session(make_create_req(
            &normal_fixture,
            normal_fixture.launch_config("cancel_normal", &[]),
            None,
            policy.clone(),
        ))
        .await
        .expect("create cancel_normal");

    let (ctrl, cancel) = CancelSignal::channel();
    let adapter_for_cancel = default_adapter.clone();
    let sid_for_cancel = h_normal.session_id.clone();
    let cancel_trigger = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        ctrl.cancel();
        adapter_for_cancel
            .interrupt(&sid_for_cancel, &RunId("run_test".to_owned()))
            .await
            .expect("interrupt");
    });

    let start = Instant::now();
    let err = default_adapter
        .send(
            make_send_req(
                &normal_fixture,
                h_normal.session_id.clone(),
                h_normal.native_session_id.clone(),
                "long task",
                policy.clone(),
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect_err("normal cancel must return Interrupted");
    cancel_trigger.await.expect("join cancel trigger");
    assert!(err.is_interrupted());
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(
        normal_fixture
            .logged_methods()
            .contains(&"session/cancel".to_owned())
    );
    default_adapter
        .dispose(&h_normal.session_id)
        .await
        .expect("dispose normal");

    // Sub-case B: Unresponsive Agent ignores `session/cancel` -> default 5s timeout escalates
    // to process-tree termination and kills both child and SIGTERM-ignoring grandchild!
    let hang_fixture = MockAcpFixture::new();
    let h_hang = default_adapter
        .create_session(make_create_req(
            &hang_fixture,
            hang_fixture.launch_config("cancel_hang", &[]),
            None,
            policy.clone(),
        ))
        .await
        .expect("create cancel_hang");

    let child_pid = default_adapter
        .live_session_pid(&h_hang.session_id)
        .expect("child pid");
    let (hang_ctrl, hang_cancel) = CancelSignal::channel();
    let trigger_hang_cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        hang_ctrl.cancel();
    });

    let cancel_started = Instant::now();
    let hang_err = default_adapter
        .send(
            make_send_req(
                &hang_fixture,
                h_hang.session_id.clone(),
                h_hang.native_session_id.clone(),
                "hang forever",
                policy,
                hang_cancel,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect_err("hung cancel must return Interrupted after 5s fallback kill");
    trigger_hang_cancel.await.expect("join hang trigger");

    assert!(hang_err.is_interrupted());
    assert!(
        cancel_started.elapsed() >= Duration::from_secs(5),
        "default cancel grace must wait ~5s before force kill (elapsed {:?})",
        cancel_started.elapsed()
    );
    assert!(
        hang_fixture
            .logged_methods()
            .contains(&"session/cancel".to_owned())
    );
    assert_eq!(default_adapter.live_session_count(), 0);

    // Verify child and grandchild processes are dead and unregistered.
    assert!(
        pigcode_host::agents::query_process_start_time(child_pid).is_none(),
        "hung ACP child process {child_pid} must be terminated"
    );
    if let Ok(gc_pid_text) = fs::read_to_string(&hang_fixture.grandchild_pid_path)
        && let Ok(gc_pid) = gc_pid_text.trim().parse::<u32>()
    {
        assert!(
            pigcode_host::agents::query_process_start_time(gc_pid).is_none(),
            "SIGTERM-ignoring grandchild {gc_pid} must also be killed by process_tree"
        );
    }
    let proc_registry = ProcessTreeRegistry::new(&hang_fixture.profile_dir);
    assert!(proc_registry.list_tracked().expect("tracked").is_empty());
}

// ---------------------------------------------------------------------------
// 10. Hard `16 MiB` Single-Message Limit Rejection (Anti-OOM)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn rejects_oversized_16mib_message_and_terminates_process() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);

    let handle = adapter
        .create_session(make_create_req(
            &fixture,
            fixture.launch_config("oversize_16mib", &[]),
            None,
            policy.clone(),
        ))
        .await
        .expect("create oversize session");
    let pid = adapter
        .live_session_pid(&handle.session_id)
        .expect("oversize child pid");

    let (_ctrl, cancel) = CancelSignal::channel();
    let err = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "trigger oversize",
                policy,
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect_err("oversized >16MiB message must fail");

    match &err {
        AgentError::Protocol { message, .. } => {
            assert!(
                message.contains("hard size limit"),
                "expected hard size limit error message, got: {message}"
            );
        }
        other => panic!("expected AgentError::Protocol for >16MiB frame, got {other:?}"),
    }
    assert_eq!(
        adapter.live_session_count(),
        0,
        "dead oversized session must be evicted from live pool"
    );
    assert!(
        pigcode_host::agents::query_process_start_time(pid).is_none(),
        "oversized ACP child process {pid} must be terminated immediately"
    );
    let registry = ProcessTreeRegistry::new(&fixture.profile_dir);
    assert!(registry.list_tracked().expect("tracked").is_empty());
}

// ---------------------------------------------------------------------------
// 11. Setup Timeout Enforced & Cleans Up Hung Subprocess
// ---------------------------------------------------------------------------

#[tokio::test]
async fn setup_timeout_aborts_hung_initialize_and_cleans_up_process() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::with_config(AcpAdapterConfig {
        timeouts: AcpTimeouts {
            setup: Duration::from_millis(300),
            terminate_grace: Duration::from_millis(200),
            ..AcpTimeouts::default()
        },
        ..AcpAdapterConfig::default()
    });

    let err = adapter
        .create_session(make_create_req(
            &fixture,
            fixture.launch_config("hang_initialize", &[]),
            None,
            ExecutionPolicySnapshot::default(),
        ))
        .await
        .expect_err("hung initialize must time out");

    assert!(
        matches!(err, AgentError::Timeout { .. }),
        "expected AgentError::Timeout, got {err:?}"
    );
    assert_eq!(adapter.live_session_count(), 0);

    let registry = ProcessTreeRegistry::new(&fixture.profile_dir);
    assert!(
        registry.list_tracked().expect("tracked").is_empty(),
        "timed-out setup subprocess must be cleaned up from agent-processes.json"
    );
}

// ---------------------------------------------------------------------------
// 12. Shared MCP Bridge Injection (HTTP Preferred + Live Call, & Stdio Fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mcp_bridge_injects_http_when_supported_and_falls_back_to_stdio() {
    let fixture = MockAcpFixture::new();
    let db_path = fixture.profile_dir.join("mcp.db");
    let storage = StorageHandle::open(&db_path).expect("open sqlite");
    let bridge = McpBridge::start_with_storage(storage.clone(), HostId("local".to_owned()))
        .await
        .expect("start mcp bridge");
    let endpoint = bridge.endpoint();

    let adapter = AcpAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false);

    // Sub-case A: Agent advertises `mcpCapabilities.http == true` -> receives HTTP MCP server
    // AND makes a live `tools/list` call into our real `McpBridge`!
    let mut req_http = make_create_req(
        &fixture,
        fixture.launch_config("mcp_http_live", &[]),
        None,
        policy.clone(),
    );
    req_http.mcp_endpoint = Some(endpoint.clone());
    let h_http = adapter
        .create_session(req_http)
        .await
        .expect("create mcp http session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let out = adapter
        .send(
            make_send_req(
                &fixture,
                h_http.session_id.clone(),
                h_http.native_session_id.clone(),
                "probe mcp",
                policy.clone(),
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("send mcp probe");
    assert_eq!(out.final_text.as_deref(), Some("mcp_tools:thread_read"));

    let http_msgs = fixture.read_logged_messages();
    let session_new = http_msgs
        .iter()
        .find(|e| e["msg"]["method"] == "session/new")
        .expect("session/new logged");
    let mcp_servers = session_new["msg"]["params"]["mcpServers"]
        .as_array()
        .expect("mcpServers array");
    assert_eq!(mcp_servers.len(), 1);
    assert_eq!(mcp_servers[0]["type"], "http");
    assert_eq!(mcp_servers[0]["name"], MCP_SERVER_NAME);
    assert_eq!(mcp_servers[0]["url"], endpoint.url);
    adapter.dispose(&h_http.session_id).await.expect("dispose");

    // Sub-case B: Agent advertises `mcpCapabilities.http == false` -> omits HTTP entry and
    // injects configured stdio MCP fallback!
    let stdio_fixture = MockAcpFixture::new();
    let mut stdio_cfg = stdio_fixture.launch_config("mcp_stdio_fallback", &[]);
    stdio_cfg.extra = json!({
        "mcpStdioFallback": {
            "name": "pigcode-stdio-bridge",
            "command": "/usr/local/bin/pigcode-mcp-stdio",
            "args": ["--mode", "stdio"],
            "env": { "PIGCODE_BRIDGE": "1" }
        }
    });
    let mut req_stdio = make_create_req(&stdio_fixture, stdio_cfg, None, policy);
    req_stdio.mcp_endpoint = Some(endpoint);

    let h_stdio = adapter
        .create_session(req_stdio)
        .await
        .expect("create mcp stdio fallback session");

    let stdio_msgs = stdio_fixture.read_logged_messages();
    let stdio_new = stdio_msgs
        .iter()
        .find(|e| e["msg"]["method"] == "session/new")
        .expect("stdio session/new logged");
    let stdio_servers = stdio_new["msg"]["params"]["mcpServers"]
        .as_array()
        .expect("stdio mcpServers array");
    assert_eq!(stdio_servers.len(), 1);
    assert!(stdio_servers[0].get("type").is_none());
    assert_eq!(stdio_servers[0]["name"], "pigcode-stdio-bridge");
    assert_eq!(
        stdio_servers[0]["command"],
        "/usr/local/bin/pigcode-mcp-stdio"
    );
    assert_eq!(stdio_servers[0]["args"], json!(["--mode", "stdio"]));
    assert_eq!(
        stdio_servers[0]["env"],
        json!([{ "name": "PIGCODE_BRIDGE", "value": "1" }])
    );

    adapter.dispose(&h_stdio.session_id).await.expect("dispose");
    bridge.shutdown().await;
    storage.shutdown().await.expect("shutdown sqlite");
}

// ---------------------------------------------------------------------------
// 13. `session/close` Timeout Force Cleanup & `stderr` Crash Diagnostics
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_close_timeout_terminates_process_and_stderr_captured_on_crash() {
    // Sub-case A: `session/close` hangs -> times out and terminates process cleanly.
    let close_fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::with_config(AcpAdapterConfig {
        timeouts: AcpTimeouts {
            close: Duration::from_millis(250),
            terminate_grace: Duration::from_millis(200),
            ..AcpTimeouts::default()
        },
        ..AcpAdapterConfig::default()
    });
    let handle = adapter
        .create_session(make_create_req(
            &close_fixture,
            close_fixture.launch_config("hang_close", &[]),
            None,
            ExecutionPolicySnapshot::default(),
        ))
        .await
        .expect("create hang_close session");
    let pid = adapter.live_session_pid(&handle.session_id).expect("pid");

    let start = Instant::now();
    adapter.dispose(&handle.session_id).await.expect("dispose");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "dispose should complete promptly after close timeout"
    );
    assert!(
        close_fixture
            .logged_methods()
            .contains(&"session/close".to_owned())
    );
    assert!(
        pigcode_host::agents::query_process_start_time(pid).is_none(),
        "hung session/close child {pid} must be terminated"
    );
    let registry = ProcessTreeRegistry::new(&close_fixture.profile_dir);
    assert!(registry.list_tracked().expect("tracked").is_empty());

    // Sub-case B: Subprocess writes diagnostic line to `stderr` and exits abruptly -> surfaced in error.
    let crash_fixture = MockAcpFixture::new();
    let err = adapter
        .create_session(make_create_req(
            &crash_fixture,
            crash_fixture.launch_config("crash_with_stderr", &[]),
            None,
            ExecutionPolicySnapshot::default(),
        ))
        .await
        .expect_err("crashing process must return Process error");
    assert!(
        matches!(err, AgentError::Process { .. }),
        "expected AgentError::Process, got {err:?}"
    );
    assert!(
        err.to_string().contains("EOF") || err.to_string().contains("fatal-diagnostic-marker"),
        "expected diagnostic EOF/stderr context, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// 14. Regression: Multi-byte UTF-8 Permission Fields Must Never Panic
// ---------------------------------------------------------------------------

#[tokio::test]
async fn multibyte_utf8_permission_fields_do_not_panic() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);

    let handle = adapter
        .create_session(make_create_req(
            &fixture,
            fixture.launch_config("permissions", &[]),
            None,
            policy.clone(),
        ))
        .await
        .expect("create utf8 perm session");

    struct Utf8AutoResponder;
    impl AgentInteractionHandler for Utf8AutoResponder {
        fn request_approval<'a>(
            &'a self,
            request: ApprovalRequest,
        ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
            Box::pin(async move {
                assert_eq!(request.payload.summary.as_deref(), Some("a执行命令检查"));
                Ok(ApprovalResolution {
                    decision: ApprovalDecision::AllowOnce,
                    reason: None,
                    updated_permissions: None,
                    updated_input: None,
                    auto_approved: false,
                })
            })
        }

        fn request_question<'a>(
            &'a self,
            request: QuestionRequest,
        ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
            Box::pin(async move {
                assert_eq!(request.questions.len(), 1);
                assert_eq!(request.questions[0].question, "请选择部署方案");
                Ok(QuestionResolution::answered(vec![QuestionAnswer {
                    question_id: request.questions[0].id.clone(),
                    selected: vec!["本地部署".to_owned()],
                    custom_text: None,
                }]))
            })
        }
    }

    let (_ctrl, cancel) = CancelSignal::channel();
    let out = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "perm_utf8_multibyte",
                policy,
                cancel,
                Arc::new(Utf8AutoResponder),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("multibyte UTF-8 permission flow must succeed without panic");

    let parsed: Value = serde_json::from_str(&out.final_text.expect("final text")).expect("json");
    assert_eq!(parsed["utf8"]["optionId"], "a选项允许一次");
    assert_eq!(parsed["inter_utf8"]["optionId"], "interaction_本地部署");

    adapter.dispose(&handle.session_id).await.expect("dispose");
}

// ---------------------------------------------------------------------------
// 15. Regression: `current_mode_update` Invalidates Cached Policy for Next Turn
// ---------------------------------------------------------------------------

#[tokio::test]
async fn current_mode_update_invalidates_applied_policy_cache() {
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let cfg = fixture.launch_config("mode_drift", &[]);
    let plan_policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, true);

    let h1 = adapter
        .create_session(make_create_req(
            &fixture,
            cfg.clone(),
            None,
            plan_policy.clone(),
        ))
        .await
        .expect("create mode_drift session");

    // Turn 1: Agent emits `current_mode_update` switching to `"default"` mid-turn.
    let (_c1, cancel1) = CancelSignal::channel();
    adapter
        .send(
            make_send_req(
                &fixture,
                h1.session_id.clone(),
                h1.native_session_id.clone(),
                "turn_exit_plan",
                plan_policy.clone(),
                cancel1,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("turn 1");

    // Turn 2: Reuse same live session requesting `plan_mode: true` again -> MUST re-send `plan`!
    let h2 = adapter
        .create_session(make_create_req(
            &fixture,
            cfg,
            h1.native_session_id.clone(),
            plan_policy.clone(),
        ))
        .await
        .expect("reuse mode_drift session");
    assert_eq!(h2.session_id, h1.session_id);

    let (_c2, cancel2) = CancelSignal::channel();
    adapter
        .send(
            make_send_req(
                &fixture,
                h2.session_id.clone(),
                h2.native_session_id.clone(),
                "turn_plan_again",
                plan_policy,
                cancel2,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect("turn 2");

    let msgs = fixture.read_logged_messages();
    let plan_sets = msgs
        .iter()
        .filter(|e| {
            e["msg"]["method"] == "session/set_config_option"
                && e["msg"]["params"]["configId"] == "mode"
                && e["msg"]["params"]["value"] == "plan"
        })
        .count();
    assert_eq!(
        plan_sets, 2,
        "after Agent current_mode_update(default), next turn requesting plan_mode=true must re-apply mode=plan"
    );

    adapter.dispose(&h1.session_id).await.expect("dispose");
}

// ---------------------------------------------------------------------------
// 16. Regression: `fork_session` Never Mutates Parent When Unsupported or Invalid
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fork_session_refuses_parent_mutation_and_validates_forked_id() {
    let adapter = AcpAdapter::new();
    let policy = ExecutionPolicySnapshot::default();

    // Case A: Agent supports `resume` ONLY (no `fork` capability) -> MUST return SessionNotFound
    // and NEVER call `session/resume` or `session/load`.
    let f_unsup = MockAcpFixture::new();
    let mut req_unsup = make_create_req(
        &f_unsup,
        f_unsup.launch_config("fork_unsupported", &[]),
        Some("parent_sess_1".to_owned()),
        policy.clone(),
    );
    req_unsup.fork_session = true;
    let err_unsup = adapter
        .create_session(req_unsup)
        .await
        .expect_err("unsupported fork must fail");
    assert!(matches!(err_unsup, AgentError::SessionNotFound { .. }));
    assert!(adapter.is_session_not_found(&err_unsup));
    assert!(
        !f_unsup
            .logged_methods()
            .contains(&"session/resume".to_owned())
    );
    assert!(
        !f_unsup
            .logged_methods()
            .contains(&"session/load".to_owned())
    );

    // Case B: Agent advertises `fork`, but returns `-32601` -> SessionNotFound, no parent resume.
    let f_32601 = MockAcpFixture::new();
    let mut req_32601 = make_create_req(
        &f_32601,
        f_32601.launch_config("fork_32601", &[]),
        Some("parent_sess_1".to_owned()),
        policy.clone(),
    );
    req_32601.fork_session = true;
    let err_32601 = adapter
        .create_session(req_32601)
        .await
        .expect_err("-32601 fork must return SessionNotFound");
    assert!(matches!(err_32601, AgentError::SessionNotFound { .. }));
    assert!(
        !f_32601
            .logged_methods()
            .contains(&"session/resume".to_owned())
    );

    // Case C: `session/fork` missing `sessionId` -> Protocol error (never falls back to parent ID).
    let f_missing = MockAcpFixture::new();
    let mut req_missing = make_create_req(
        &f_missing,
        f_missing.launch_config("fork_missing_id", &[]),
        Some("parent_sess_1".to_owned()),
        policy.clone(),
    );
    req_missing.fork_session = true;
    let err_missing = adapter
        .create_session(req_missing)
        .await
        .expect_err("missing forked sessionId must fail with Protocol");
    assert!(matches!(err_missing, AgentError::Protocol { .. }));

    // Case D: `session/fork` returns parent ID unchanged -> Protocol error.
    let f_same = MockAcpFixture::new();
    let mut req_same = make_create_req(
        &f_same,
        f_same.launch_config("fork_same_id", &[]),
        Some("parent_sess_1".to_owned()),
        policy.clone(),
    );
    req_same.fork_session = true;
    let err_same = adapter
        .create_session(req_same)
        .await
        .expect_err("unchanged parent sessionId must fail with Protocol");
    assert!(matches!(err_same, AgentError::Protocol { .. }));

    // Case E: Valid `session/fork` returns distinct child ID -> succeeds!
    let f_ok = MockAcpFixture::new();
    let mut req_ok = make_create_req(
        &f_ok,
        f_ok.launch_config("fork_ok", &[]),
        Some("parent_sess_1".to_owned()),
        policy,
    );
    req_ok.fork_session = true;
    let forked = adapter.create_session(req_ok).await.expect("valid fork");
    assert_eq!(
        forked.native_session_id.as_deref(),
        Some("forked_child_session_2")
    );
    adapter.dispose(&forked.session_id).await.expect("dispose");
}

// ---------------------------------------------------------------------------
// 17. Regression: Stdout EOF Cleans Up Lingering Process Tree & Complete NUL Validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stdout_eof_terminates_lingering_process_tree_and_nul_validation_covers_all_fields() {
    // Sub-case A: Child closes stdout while staying alive + spawning grandchild -> both killed!
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::with_config(AcpAdapterConfig {
        timeouts: AcpTimeouts {
            terminate_grace: Duration::from_millis(250),
            ..AcpTimeouts::default()
        },
        ..AcpAdapterConfig::default()
    });
    let policy = ExecutionPolicySnapshot::default();
    let handle = adapter
        .create_session(make_create_req(
            &fixture,
            fixture.launch_config("eof_lingering_child", &[]),
            None,
            policy.clone(),
        ))
        .await
        .expect("create eof_lingering_child session");
    let pid = adapter.live_session_pid(&handle.session_id).expect("pid");

    let (_ctrl, cancel) = CancelSignal::channel();
    let err = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "close stdout early",
                policy,
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            CollectingSink::new(),
        )
        .await
        .expect_err("early stdout EOF must fail turn");
    assert!(matches!(err, AgentError::Process { .. }));
    assert_eq!(adapter.live_session_count(), 0);
    assert!(
        pigcode_host::agents::query_process_start_time(pid).is_none(),
        "lingering ACP child {pid} must be terminated on stdout EOF"
    );
    if let Ok(gc_text) = fs::read_to_string(&fixture.grandchild_pid_path)
        && let Ok(gc_pid) = gc_text.trim().parse::<u32>()
    {
        assert!(
            pigcode_host::agents::query_process_start_time(gc_pid).is_none(),
            "lingering grandchild {gc_pid} must be terminated on stdout EOF"
        );
    }
    let registry = ProcessTreeRegistry::new(&fixture.profile_dir);
    assert!(registry.list_tracked().expect("tracked").is_empty());

    // Sub-case B: NUL bytes in `extra.env` and `mcpStdioFallback.{name,args,env}` are rejected.
    let bad_configs = [
        json!({ "env": { "BAD\0KEY": "1" } }),
        json!({ "env": { "KEY": "bad\0val" } }),
        json!({ "mcpStdioFallback": { "name": "bad\0name", "command": "node" } }),
        json!({ "mcpStdioFallback": { "command": "node", "args": ["ok", "bad\0arg"] } }),
        json!({ "mcpStdioFallback": { "command": "node", "env": { "K\0": "v" } } }),
        json!({ "mcpStdioFallback": { "command": "node", "env": { "K": "v\0" } } }),
    ];
    for extra in bad_configs {
        let cfg = AgentLaunchConfig {
            binary_path: Some(python_executable()),
            extra,
            ..AgentLaunchConfig::default()
        };
        let err = resolve_acp_launch(&cfg).expect_err("NUL byte must be rejected");
        assert!(
            matches!(err, AgentError::InvalidConfig { .. }),
            "expected InvalidConfig for NUL byte, got {err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 18. Slice 3: AcpExtensionRegistry Live Session Interception & Skipped MCP Notice
// ---------------------------------------------------------------------------

struct MockVendorExtension {
    notifications: Arc<Mutex<Vec<(String, Value)>>>,
}

impl AcpExtensionHandler for MockVendorExtension {
    fn method_prefix(&self) -> &str {
        "vendor/"
    }

    fn handle_request<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        ctx: &'a AcpExtensionContext,
    ) -> BoxFuture<'a, Result<Option<Value>, AcpExtensionError>> {
        Box::pin(async move {
            if method == "vendor/ping" {
                let nonce = params
                    .get("nonce")
                    .and_then(Value::as_str)
                    .unwrap_or("missing")
                    .to_owned();
                ctx.emit_notice(
                    Some("vendor.ping".to_owned()),
                    format!("extension ping handled for {}", ctx.meta().agent_id),
                    Some(pigcode_protocol::NoticeLevel::Info),
                )
                .await?;
                return Ok(Some(json!({
                    "echo": nonce,
                    "sessionId": ctx.meta().native_session_id,
                })));
            }
            Ok(None)
        })
    }

    fn handle_notification<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
        _ctx: &'a AcpExtensionContext,
    ) -> BoxFuture<'a, Result<bool, AcpExtensionError>> {
        Box::pin(async move {
            self.notifications
                .lock()
                .expect("lock vendor notifications")
                .push((method.to_owned(), params.clone()));
            Ok(true)
        })
    }
}

#[tokio::test]
async fn acp_session_dispatches_extensions_and_emits_skipped_mcp_transport_notice() {
    let fixture = MockAcpFixture::new();
    let recorded_notifs = Arc::new(Mutex::new(Vec::new()));
    let ext_registry = Arc::new(AcpExtensionRegistry::new());
    ext_registry
        .register(Arc::new(MockVendorExtension {
            notifications: Arc::clone(&recorded_notifs),
        }))
        .expect("register vendor extension");

    let adapter = AcpAdapter::new().with_extension_registry(ext_registry);
    let policy = ExecutionPolicySnapshot::default();

    let mut create_req = make_create_req(
        &fixture,
        fixture.launch_config("extension_and_mcp_skip", &[]),
        None,
        policy.clone(),
    );
    create_req.compiled_mcp = vec![
        CompiledMcpServer {
            id: "mcp_http_skip".to_owned(),
            name: "remote-http-only".to_owned(),
            wire_name: None,
            transport: CompiledMcpTransport::Http {
                url: "https://example.com/mcp".to_owned(),
                headers: BTreeMap::new(),
            },
        },
        CompiledMcpServer {
            id: "mcp_stdio_keep".to_owned(),
            name: "local-stdio-mcp".to_owned(),
            wire_name: None,
            transport: CompiledMcpTransport::Stdio {
                command: "echo".to_owned(),
                args: vec!["hi".to_owned()],
                cwd: None,
                env: BTreeMap::new(),
            },
        },
    ];
    create_req.capabilities_fingerprint = "fp-ext-1".to_owned();

    let handle = adapter
        .create_session(create_req)
        .await
        .expect("establish extension_and_mcp_skip session");

    let (_ctrl, cancel) = CancelSignal::channel();
    let sink = CollectingSink::new();
    let outcome = adapter
        .send(
            make_send_req(
                &fixture,
                handle.session_id.clone(),
                handle.native_session_id.clone(),
                "trigger extensions",
                policy,
                cancel,
                Arc::new(DenyAllInteractions),
            ),
            sink.clone(),
        )
        .await
        .expect("send turn");

    assert_eq!(
        outcome.final_text.as_deref(),
        Some(format!("ext-ok echo=abc123 unk={JSONRPC_METHOD_NOT_FOUND}").as_str())
    );

    let events = sink.snapshot();
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            AgentEvent::Notice { key: Some(k), message, .. }
                if k == "mcp.transport_unsupported" && message.contains("remote-http-only")
        )),
        "expected mcp.transport_unsupported notice for skipped HTTP MCP server, got: {events:?}"
    );
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            AgentEvent::Notice { key: Some(k), message, .. }
                if k == "vendor.ping" && message.contains("acp")
        )),
        "expected vendor.ping notice emitted by AcpExtensionHandler, got: {events:?}"
    );

    {
        let notifs = recorded_notifs.lock().expect("lock recorded_notifs");
        assert_eq!(notifs.len(), 1);
        assert_eq!(notifs[0].0, "vendor/telemetry");
        assert_eq!(notifs[0].1["value"], 42);
    }

    // Verify `session/new` forwarded stdio MCP while skipping unsupported HTTP MCP.
    let log = fixture.read_logged_messages();
    let session_new = log
        .iter()
        .find(|rec| rec["kind"] == "inbound" && rec["msg"]["method"] == "session/new")
        .expect("session/new logged");
    let servers = session_new["msg"]["params"]["mcpServers"]
        .as_array()
        .expect("mcpServers array");
    assert!(servers.iter().any(|s| s["name"] == "local-stdio-mcp"));
    assert!(!servers.iter().any(|s| s["name"] == "remote-http-only"));

    adapter.dispose(&handle.session_id).await.expect("dispose");
}

// ---------------------------------------------------------------------------
// 11. ACP Runtime Reasoning Effort Policy (model-first ordering, unsupported
//     skip, `"default"` reset, legacy leveled model normalization, flat fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn acp_effort_policy_ordering_legacy_normalization_and_flat_variant_fallback() {
    // Part A: `effort_policy` server supporting dynamic per-model `thought_level` configOptions.
    let fixture = MockAcpFixture::new();
    let adapter = AcpAdapter::new();
    let cfg = fixture.launch_config("effort_policy", &[]);

    // 1. Legacy leveled `model_id` (`gemini-4-neon-xhigh`, `effort: None`) normalizes to
    //    `model = "gemini-4-neon"` FIRST, then `thought_level = "xhigh"`!
    let legacy_policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
        .with_model(Some("gemini-4-neon-xhigh".to_owned()));
    let h = adapter
        .create_session(make_create_req(
            &fixture,
            cfg.clone(),
            None,
            legacy_policy.clone(),
        ))
        .await
        .expect("create_session with legacy leveled model");

    let extract_set_cfg = |f: &MockAcpFixture| -> Vec<(String, String)> {
        f.read_logged_messages()
            .into_iter()
            .filter(|e| e["msg"]["method"] == "session/set_config_option")
            .map(|e| {
                (
                    e["msg"]["params"]["configId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    e["msg"]["params"]["value"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                )
            })
            .collect()
    };

    let calls_1 = extract_set_cfg(&fixture);
    assert_eq!(
        calls_1,
        vec![
            ("mode".to_owned(), "bypassPermissions".to_owned()),
            ("model".to_owned(), "gemini-4-neon".to_owned()),
            ("thought_level".to_owned(), "xhigh".to_owned()),
        ],
        "must apply model BEFORE thought_level and normalize legacy leveled ID"
    );

    // 2. Clearing `effort` to `None` on `gemini-4-neon` (which offers `"default"` while current is
    //    `"xhigh"`) resets `thought_level` back to `"default"`.
    let reset_policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
        .with_model(Some("gemini-4-neon".to_owned()))
        .with_effort(None);
    let (_ctrl1, cancel1) = CancelSignal::channel();
    let sink1 = CollectingSink::new();
    let _ = adapter
        .send(
            make_send_req(
                &fixture,
                h.session_id.clone(),
                h.native_session_id.clone(),
                "reset effort",
                reset_policy,
                cancel1,
                Arc::new(DenyAllInteractions),
            ),
            sink1,
        )
        .await
        .expect("turn 1 reset effort");

    let calls_2 = extract_set_cfg(&fixture);
    assert_eq!(
        calls_2.last(),
        Some(&("thought_level".to_owned(), "default".to_owned())),
        "clearing effort on model with explicit `default` choice must reset thought_level"
    );

    // 3. Switching to `claude-opus-5-5` with `effort = Some("xhigh")` (unsupported by Opus, which
    //    only offers `[low, medium, high]`) switches model cleanly and skips `thought_level`!
    let unsupported_policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
        .with_model(Some("claude-opus-5-5".to_owned()))
        .with_effort(Some("xhigh".to_owned()));
    let (_ctrl2, cancel2) = CancelSignal::channel();
    let sink2 = CollectingSink::new();
    let _ = adapter
        .send(
            make_send_req(
                &fixture,
                h.session_id.clone(),
                h.native_session_id.clone(),
                "unsupported xhigh on opus",
                unsupported_policy,
                cancel2,
                Arc::new(DenyAllInteractions),
            ),
            sink2,
        )
        .await
        .expect("turn 2 unsupported effort skip");

    let calls_3 = extract_set_cfg(&fixture);
    assert_eq!(
        &calls_3[calls_2.len()..],
        &[("model".to_owned(), "claude-opus-5-5".to_owned())],
        "unsupported effort for target model must be skipped cleanly without error"
    );

    // 4. Switching back to `gemini-4-neon` with `effort = Some("low")` applies `model` FIRST,
    //    refreshes config_options, and THEN applies `thought_level = "low"`!
    let switch_back_policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
        .with_model(Some("gemini-4-neon".to_owned()))
        .with_effort(Some("low".to_owned()));
    let (_ctrl3, cancel3) = CancelSignal::channel();
    let sink3 = CollectingSink::new();
    let _ = adapter
        .send(
            make_send_req(
                &fixture,
                h.session_id.clone(),
                h.native_session_id.clone(),
                "switch back with low",
                switch_back_policy,
                cancel3,
                Arc::new(DenyAllInteractions),
            ),
            sink3,
        )
        .await
        .expect("turn 3 model switch + re-apply effort");

    let calls_4 = extract_set_cfg(&fixture);
    assert_eq!(
        &calls_4[calls_3.len()..],
        &[
            ("model".to_owned(), "gemini-4-neon".to_owned()),
            ("thought_level".to_owned(), "low".to_owned()),
        ],
        "switching model must re-apply effort AFTER model switch"
    );

    adapter.dispose(&h.session_id).await.expect("dispose");

    // Part B: Legacy `flat_variant_effort` server with NO `thought_level` configOption and flat
    //         `<family>:<level>` / `<family>-<level>` entries in `models.availableModels`.
    let flat_fixture = MockAcpFixture::new();
    let flat_cfg = flat_fixture.launch_config("flat_variant_effort", &[]);
    let flat_policy_1 = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
        .with_model(Some("gpt-5".to_owned()))
        .with_effort(Some("high".to_owned()));
    let h_flat = adapter
        .create_session(make_create_req(
            &flat_fixture,
            flat_cfg.clone(),
            None,
            flat_policy_1,
        ))
        .await
        .expect("create flat_variant_effort session");

    let extract_set_model = |f: &MockAcpFixture| -> Vec<String> {
        f.read_logged_messages()
            .into_iter()
            .filter(|e| e["msg"]["method"] == "session/set_model")
            .map(|e| {
                e["msg"]["params"]["modelId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    };

    assert_eq!(
        extract_set_model(&flat_fixture),
        vec!["gpt-5:high".to_owned()],
        "flat-variant fallback should resolve `gpt-5` + `high` to `gpt-5:high`"
    );

    // Changing effort on the same family (`gpt-5` + `max`) resolves to `gpt-5-max`!
    let flat_policy_2 = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
        .with_model(Some("gpt-5".to_owned()))
        .with_effort(Some("max".to_owned()));
    let (_ctrl4, cancel4) = CancelSignal::channel();
    let sink4 = CollectingSink::new();
    let _ = adapter
        .send(
            make_send_req(
                &flat_fixture,
                h_flat.session_id.clone(),
                h_flat.native_session_id.clone(),
                "flat switch to max",
                flat_policy_2,
                cancel4,
                Arc::new(DenyAllInteractions),
            ),
            sink4,
        )
        .await
        .expect("flat turn 2");

    assert_eq!(
        extract_set_model(&flat_fixture),
        vec!["gpt-5:high".to_owned(), "gpt-5-max".to_owned()],
        "effort change on flat-variant server must apply `<mid>-<eff>` fallback"
    );

    adapter
        .dispose(&h_flat.session_id)
        .await
        .expect("dispose flat");
}

#[tokio::test]
async fn first_party_acp_applies_session_mode_provider_model_and_effort_in_order() {
    for (scenario, kind, model, expected) in [
        (
            "kiro_v3",
            "kiro",
            "sonnet",
            vec![
                ("autopilot", "off"),
                ("model", "sonnet"),
                ("effortLevel", "high"),
            ],
        ),
        (
            "fx_gateway",
            "fx",
            "google:flash",
            vec![
                ("mode", "ask"),
                ("provider", "google"),
                ("model", "flash"),
                ("effort", "high"),
            ],
        ),
    ] {
        let fixture = MockAcpFixture::new();
        let adapter = AcpAdapter::new();
        let mut cfg = fixture.launch_config(scenario, &[]);
        cfg.extra = json!({"driverKind":kind});
        let mut policy = ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false)
            .with_model(Some(model.into()))
            .with_effort(Some("high".into()));
        policy.enforce_host_approval_hooks = true;
        let handle = adapter
            .create_session(make_create_req(&fixture, cfg, None, policy))
            .await
            .expect("configured");
        let messages = fixture.read_logged_messages();
        let writes: Vec<_> = messages
            .iter()
            .filter(|e| e["msg"]["method"] == "session/set_config_option")
            .map(|e| {
                let p = &e["msg"]["params"];
                (
                    p["configId"].as_str().unwrap(),
                    p["value"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(writes, expected, "{kind}");
        adapter.dispose(&handle.session_id).await.unwrap();
    }
}

#[tokio::test]
async fn kiro_must_not_run_when_supervised_mode_is_missing_or_ignored() {
    for scenario in ["kiro_unsupported", "kiro_ignored"] {
        let fixture = MockAcpFixture::new();
        let adapter = AcpAdapter::new();
        let mut cfg = fixture.launch_config(scenario, &[]);
        cfg.extra = json!({"driverKind":"kiro"});
        let policy = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, false);
        let result = adapter
            .create_session(make_create_req(&fixture, cfg, None, policy))
            .await;
        assert!(
            result.is_err(),
            "cannot continue in autopilot for {scenario}"
        );
        assert_eq!(adapter.live_session_count(), 0);
    }
}
