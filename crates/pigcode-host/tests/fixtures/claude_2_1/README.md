# Claude Code CLI 2.1.x 真实双向 `stream-json` 回归夹具

本目录存放采集自真实已登录本机 **Claude Code CLI `2.1.333 (Claude Code)`** 的 4 幕脱敏双向 `stream-json` NDJSON 回归样本，用于持续验证 `pigcode-host` 的 `ClaudeAdapter` 解析器与控制环（对应 `tests/claude_adapter.rs` 中的 `replay_claude_2_1_golden_fixtures_if_present` 自动扫描测试）。

## 采集环境与启动参数

- **CLI 版本**：`2.1.333 (Claude Code)`（macOS arm64）
- **采集日期**：`2026-12-01`
- **启动参数（D5 路线 A）**：
  ```text
  claude -p \
    --output-format stream-json \
    --input-format stream-json \
    --verbose \
    --include-partial-messages \
    --forward-subagent-text \
    --setting-sources user,project,local \
    --permission-mode default \
    --permission-prompt-tool stdio
  ```

## 四幕样本说明

| 文件 | 覆盖场景 | 关键帧特征 |
| --- | --- | --- |
| `01-streaming-text.ndjson` | `initialize` 探测 + 纯文本流式输出 | `system:hook_started` / `hook_response` → `control_response(initialize)` → `system:init` → `system:status` → `stream_event`（`message_start` / `content_block_start` / `content_block_delta` / `content_block_stop` / `message_delta` / `message_stop`）→ `assistant` → `result:success` |
| `02-can-use-tool.ndjson` | 工具审批控制环（`Write` 与 `Bash` 两次实时审批） | 真实 `control_request(subtype: "can_use_tool")`（含 `permission_suggestions`、`tool_use_id`、`display_name`、`description`、`decision_reason_type`）→ 宿主回传 `control_response(allow + updatedInput)` → `user(tool_result)` → `assistant` → `result:success` |
| `03-ask-user-question.ndjson` | 交互式提问工具（`AskUserQuestion`） | 真实 `control_request(can_use_tool, tool_name: "AskUserQuestion", requires_user_interaction: true)` → 宿主回传 `updatedInput.answers` → `user(tool_result)` 确认已采纳答案 → `assistant` → `result:success` |
| `04-interrupt.ndjson` | 流式输出中途优雅中断（`control_request(interrupt)`） | 接收 8 条 `stream_event` 后下发 `control_request(subtype: "interrupt")` → 收到 `control_response(success, response: {"still_queued": []})` → 立即收尾 `result:error_during_execution`（`terminal_reason: "aborted_streaming"`） |

## 脱敏处理

入库前已做严格去敏，保留 100% 原始帧类型、字段结构与事件顺序：

- 替换所有本机用户名、临时工作目录路径与本地 Unix socket PID 为通用占位路径（`/workspace/pigcode-fixture`、`/home/developer/...`、`/tmp/cc-socks/12345.sock`）。
- 匿名化 `session_id` / `uuid` / `pid` / `account` 令牌来源，清空本机个人插件列表、`mcp_servers` 与第三方 MCP 工具项，裁剪自定义命令/模型目录为代表性规范条目。
- 全文件通过敏感词与邮箱/令牌正则扫描（零个人数据残留）。

## 实测 `2.1.333` 字段观察记录

1. `claude 2.1.333` 的 `--help` 虽在 `--permission-mode` 候选列表中展示 `manual`，但实测仍完全兼容并接受 `--permission-mode default` 与 `--permission-prompt-tool stdio`，`system:init` 回报 `"permissionMode": "default"`。
2. `system:init` 使用 camelCase `"permissionMode"`（而非 snake_case `"permission_mode"`），且新增了 `system:hook_started`、`system:hook_response`、`system:status`、`system:thinking_tokens` 四类系统帧；`StreamNormalizer` 均将其安全归约为 `AgentEvent::Activity`。
3. `control_request(can_use_tool)` 额外携带 `display_name`、`description`、`tool_use_id`、`requires_user_interaction`、`decision_reason_type`，`result` 额外携带 `terminal_reason`（中断时为 `"aborted_streaming"`）；现有解析器与中断处理链路（`interrupt_requested` 优先映射为 `AgentError::Interrupted`）均 100% 兼容通过。

## 回归复验命令

```bash
cargo test -p pigcode-host --test claude_adapter
```
