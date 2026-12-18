#!/usr/bin/env node
'use strict';

import { createInterface } from 'node:readline';

if (process.argv.includes('--version')) {
  process.stdout.write('mock-acp-agent 1.2.3\n');
  process.exit(0);
}

const scenario = process.env.MOCK_SCENARIO || 'basic';
let sessionCounter = 0;
let nextClientReqId = 100;
const pendingClient = new Map();
const cancelledSessions = new Set();

function send(obj) {
  process.stdout.write(`${JSON.stringify(obj)}\n`);
}

function sendResult(id, result) {
  send({ jsonrpc: '2.0', id, result });
}

function sendError(id, code, message) {
  send({ jsonrpc: '2.0', id, error: { code, message } });
}

function sendUpdate(sessionId, update) {
  send({
    jsonrpc: '2.0',
    method: 'session/update',
    params: { sessionId, update },
  });
}

function requestPermission(sessionId, toolCall, options) {
  const id = nextClientReqId++;
  return new Promise((resolve) => {
    pendingClient.set(id, resolve);
    send({
      jsonrpc: '2.0',
      id,
      method: 'session/request_permission',
      params: { sessionId, toolCall, options },
    });
  });
}

async function handlePrompt(reqId, params) {
  const sid = params?.sessionId;
  const promptBlocks = params?.prompt ?? [];
  const promptText = promptBlocks
    .map((b) => (typeof b?.text === 'string' ? b.text : ''))
    .join('\n')
    .trim();

  if (promptText === 'trigger_32002' || scenario === 'session_not_found') {
    sendError(reqId, -32002, `session ${sid} not found`);
    return;
  }

  if (scenario === 'approval' || promptText === 'need_approval') {
    sendUpdate(sid, {
      sessionUpdate: 'tool_call',
      toolCallId: 'tc_build_1',
      title: 'Run shell command',
      kind: 'execute',
      status: 'pending',
      rawInput: { command: 'echo hello' },
    });
    const resp = await requestPermission(
      sid,
      {
        toolCallId: 'tc_build_1',
        title: 'Run shell command',
        kind: 'execute',
        rawInput: { command: 'echo hello' },
      },
      [
        { optionId: 'allow-once', name: 'Allow once', kind: 'allow_once' },
        { optionId: 'reject-once', name: 'Reject', kind: 'reject_once' },
      ],
    );
    const outcome = resp?.result?.outcome ?? { outcome: 'cancelled' };
    sendUpdate(sid, {
      sessionUpdate: 'tool_call_update',
      toolCallId: 'tc_build_1',
      status: 'completed',
      rawOutput: { outcome },
    });
    sendUpdate(sid, {
      sessionUpdate: 'agent_message_chunk',
      content: { type: 'text', text: `approval:${JSON.stringify(outcome)}` },
    });
    sendResult(reqId, { stopReason: 'end_turn' });
    return;
  }

  if (scenario === 'question' || promptText === 'need_question') {
    const resp = await requestPermission(
      sid,
      {
        toolCallId: 'interaction_db',
        title: 'Which database?',
        kind: 'other',
        rawInput: { question: 'Which database?', header: 'DB' },
      },
      [
        { optionId: 'interaction_sqlite', name: 'SQLite', kind: 'allow_once' },
        { optionId: 'interaction_pg', name: 'PostgreSQL', kind: 'allow_once' },
        { optionId: 'reject-cancel', name: 'Cancel', kind: 'reject_once' },
      ],
    );
    const outcome = resp?.result?.outcome ?? { outcome: 'cancelled' };
    sendUpdate(sid, {
      sessionUpdate: 'agent_message_chunk',
      content: { type: 'text', text: `question:${JSON.stringify(outcome)}` },
    });
    sendResult(reqId, { stopReason: 'end_turn' });
    return;
  }

  if (scenario === 'wait_cancel' || promptText === 'wait_cancel') {
    cancelledSessions.delete(sid);
    sendUpdate(sid, {
      sessionUpdate: 'agent_message_chunk',
      content: { type: 'text', text: 'starting...' },
    });
    // Hold open on a permission request so interrupt() exercises cancelling the pending oneshot.
    const resp = await requestPermission(
      sid,
      {
        toolCallId: 'tc_slow',
        title: 'Slow op',
        kind: 'execute',
        rawInput: { command: 'sleep 60' },
      },
      [
        { optionId: 'allow-once', name: 'Allow once', kind: 'allow_once' },
        { optionId: 'reject-once', name: 'Reject', kind: 'reject_once' },
      ],
    );
    const outcome = resp?.result?.outcome ?? { outcome: 'cancelled' };
    if (cancelledSessions.has(sid) || outcome?.outcome === 'cancelled') {
      sendResult(reqId, { stopReason: 'cancelled' });
    } else {
      sendResult(reqId, { stopReason: 'end_turn' });
    }
    return;
  }

  sendUpdate(sid, {
    sessionUpdate: 'available_commands_update',
    availableCommands: [{ name: 'review', description: 'Review diff' }],
  });
  sendUpdate(sid, {
    sessionUpdate: 'agent_message_chunk',
    content: { type: 'text', text: 'Hello ' },
  });
  sendUpdate(sid, {
    sessionUpdate: 'agent_message_chunk',
    content: { type: 'text', text: `world: ${promptText}` },
  });
  sendResult(reqId, { stopReason: 'end_turn' });
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try {
    msg = JSON.parse(trimmed);
  } catch {
    return;
  }

  if (msg.id !== undefined && msg.method === undefined) {
    const waiter = pendingClient.get(msg.id);
    if (waiter) {
      pendingClient.delete(msg.id);
      waiter(msg);
    }
    return;
  }

  const { id, method, params } = msg;
  switch (method) {
    case 'initialize':
      sendResult(id, {
        protocolVersion: 1,
        agentCapabilities: {
          loadSession: false,
          mcpCapabilities: { http: true, sse: false },
          sessionCapabilities: { resume: {}, close: {} },
        },
        authMethods: [],
        agentInfo: { name: 'mock-acp-agent', version: '1.2.3' },
      });
      break;
    case 'session/new': {
      const sid = `acp_native_${++sessionCounter}`;
      sendResult(id, {
        sessionId: sid,
        models: {
          currentModelId: 'mock-fast',
          availableModels: [
            { modelId: 'mock-fast', name: 'Mock Fast' },
            { modelId: 'mock-pro', name: 'Mock Pro' },
          ],
        },
        modes: {
          currentModeId: 'default',
          availableModes: [
            { id: 'default', name: 'Default' },
            { id: 'bypassPermissions', name: 'Full Access' },
          ],
        },
      });
      sendUpdate(sid, {
        sessionUpdate: 'available_commands_update',
        availableCommands: [{ name: 'plan', description: 'Create plan' }],
      });
      break;
    }
    case 'session/resume':
      sendError(id, -32002, 'resume session not found');
      break;
    case 'session/set_mode':
    case 'session/set_model':
    case 'session/set_config_option':
      sendResult(id, {});
      break;
    case 'session/prompt':
      void handlePrompt(id, params);
      break;
    case 'session/cancel':
      if (params?.sessionId) {
        cancelledSessions.add(params.sessionId);
      }
      break;
    case 'session/close':
      sendResult(id, {});
      break;
    default:
      if (id !== undefined) {
        sendError(id, -32601, `method not found: ${method}`);
      }
      break;
  }
});

rl.on('close', () => {
  process.exit(0);
});
