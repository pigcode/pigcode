'use strict';

import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const pkgDir = resolve(__dirname, '..');
const mockAcpScript = resolve(__dirname, 'mock-acp.mjs');
const require = createRequire(import.meta.url);

const {
  AgentRuntime,
  PigcodeAgentError,
  captureLoginShellPath,
  sweepOrphanedProcesses,
} = require(resolve(pkgDir, 'index.js'));

function withTempDir(prefix) {
  return mkdtempSync(join(tmpdir(), prefix));
}

function mockAcpLaunchConfig(scenario = 'basic') {
  return {
    instanceId: `mock-${scenario}`,
    binaryPath: process.execPath,
    launchArgs: [mockAcpScript],
    env: { MOCK_SCENARIO: scenario },
  };
}

test('listAdapters returns all 7 built-in adapters with features and kebab-case modes', async () => {
  const profileDir = withTempDir('pigcode-napi-list-');
  const runtime = new AgentRuntime({ profileDir, sweepOrphansOnStart: false });
  try {
    const adapters = runtime.listAdapters();
    const ids = adapters.map((a) => a.id).sort();
    assert.deepEqual(ids, ['acp', 'claude', 'codex', 'cursor', 'muse', 'opencode', 'pi']);
    for (const adapter of adapters) {
      assert.equal(typeof adapter.displayName, 'string');
      assert.equal(typeof adapter.handlesImages, 'boolean');
      assert.equal(typeof adapter.features.streamingText, 'boolean');
      assert.ok(Array.isArray(adapter.executionModes) && adapter.executionModes.length > 0);
      assert.ok(adapter.executionModes.includes('full-access'));
    }
  } finally {
    await runtime.shutdown(1000);
    // shutdown() must be idempotent.
    await runtime.shutdown(1000);
    rmSync(profileDir, { recursive: true, force: true });
  }
});

test('constructor and methods reject invalid inputs with structured PigcodeAgentError', async () => {
  assert.throws(
    () => new AgentRuntime({ profileDir: '   ' }),
    (err) => err instanceof PigcodeAgentError && err.code === 'invalid-config' && !err.retryable,
  );

  const profileDir = withTempDir('pigcode-napi-err-');
  const runtime = new AgentRuntime({ profileDir, sweepOrphansOnStart: false });
  try {
    await assert.rejects(
      () => runtime.detect('does-not-exist', '{}'),
      (err) =>
        err instanceof PigcodeAgentError &&
        err.code === 'adapter-not-found' &&
        err.sessionNotFound === false,
    );

    await assert.rejects(
      () => runtime.detect('acp', '{not-json'),
      (err) => err instanceof PigcodeAgentError && err.code === 'invalid-config',
    );

    assert.equal(runtime.resolveInteraction('req_missing', '{}'), false);

    // Calling after shutdown yields an interrupted PigcodeAgentError.
    await runtime.shutdown(1000);
    await assert.rejects(
      () => runtime.detect('acp', '{}'),
      (err) => err instanceof PigcodeAgentError && err.code === 'interrupted',
    );
  } finally {
    rmSync(profileDir, { recursive: true, force: true });
  }
});

test('captureLoginShellPath returns string on POSIX or null without throwing', async () => {
  const captured = await captureLoginShellPath();
  if (process.platform === 'win32') {
    assert.equal(captured, null);
  } else if (captured !== null) {
    assert.equal(typeof captured, 'string');
    assert.ok(captured.length > 0);
  }
});

test('detect, listModels, listCommands, invalidateModelCache, and streaming send via mock ACP', async () => {
  const profileDir = withTempDir('pigcode-napi-basic-');
  const workDir = withTempDir('pigcode-napi-cwd-');
  const runtime = new AgentRuntime({ profileDir });
  try {
    const cfgJson = JSON.stringify(mockAcpLaunchConfig('basic'));

    const detection = JSON.parse(await runtime.detect('acp', cfgJson));
    assert.equal(detection.available, true);

    const models = JSON.parse(await runtime.listModels('acp', cfgJson, false));
    assert.ok(Array.isArray(models));
    assert.ok(models.some((m) => m.id === 'mock-fast'));
    runtime.invalidateModelCache('acp', cfgJson);
    runtime.invalidateModelCache('acp', null);

    const commands = JSON.parse(await runtime.listCommands('acp', cfgJson));
    assert.ok(Array.isArray(commands));

    const interactions = [];
    const session = await runtime.createSession(
      'acp',
      JSON.stringify({
        cwd: workDir,
        policy: { permissionMode: 'approval-required', planMode: false },
        launchConfig: mockAcpLaunchConfig('basic'),
      }),
      (reqJson) => interactions.push(JSON.parse(reqJson)),
    );

    assert.equal(session.adapterId, 'acp');
    assert.ok(session.sessionId.length > 0);
    assert.ok(session.nativeSessionId?.startsWith('acp_native_'));

    const events = [];
    const outcome = JSON.parse(
      await session.send(
        JSON.stringify({
          prompt: 'ping',
          policy: { permissionMode: 'approval-required', planMode: false },
        }),
        (evJson) => events.push(JSON.parse(evJson)),
      ),
    );

    assert.equal(outcome.stopReason, 'end_turn');
    assert.equal(interactions.length, 0);
    const streamed = events
      .filter((e) => e.type === 'delta' && e.kind === 'text')
      .map((e) => e.delta)
      .join('');
    assert.ok(streamed.includes('Hello world: ping'), `unexpected streamed text: ${streamed}`);

    // Unimplemented steer returns false cleanly.
    const steered = await session.steer(JSON.stringify({ runId: 'run_1', prompt: 'later' }));
    assert.equal(steered, false);

    await session.dispose();
    // dispose() must be idempotent.
    await session.dispose();
  } finally {
    await runtime.shutdown(1000);
    rmSync(profileDir, { recursive: true, force: true });
    rmSync(workDir, { recursive: true, force: true });
  }
});

test('onInteraction + resolveInteraction bridges approval and question, retaining waiter on bad JSON', async () => {
  const profileDir = withTempDir('pigcode-napi-inter-');
  const workDir = withTempDir('pigcode-napi-cwd-');
  const runtime = new AgentRuntime({ profileDir });
  try {
    const seen = [];
    const session = await runtime.createSession(
      'acp',
      JSON.stringify({
        cwd: workDir,
        policy: { permissionMode: 'approval-required', planMode: false },
        launchConfig: mockAcpLaunchConfig('dispatch'),
      }),
      (reqJson) => {
        const req = JSON.parse(reqJson);
        seen.push(req);
        if (req.kind === 'approval') {
          // Malformed resolution must throw InvalidConfig and NOT drop the pending waiter.
          assert.throws(
            () => runtime.resolveInteraction(req.requestId, '{bad'),
            (err) => err instanceof PigcodeAgentError && err.code === 'invalid-config',
          );
          const ok = runtime.resolveInteraction(
            req.requestId,
            JSON.stringify({ decision: 'allow-once' }),
          );
          assert.equal(ok, true);
          // Second resolve returns false.
          assert.equal(
            runtime.resolveInteraction(req.requestId, JSON.stringify({ decision: 'deny' })),
            false,
          );
        } else if (req.kind === 'question') {
          const q = req.payload.questions[0];
          const ok = runtime.resolveInteraction(
            req.requestId,
            JSON.stringify({
              answered: true,
              answers: [{ questionId: q.id, selected: ['SQLite'] }],
            }),
          );
          assert.equal(ok, true);
        }
      },
    );

    const approvalEvents = [];
    await session.send(
      JSON.stringify({
        prompt: 'need_approval',
        policy: { permissionMode: 'approval-required', planMode: false },
      }),
      (evJson) => approvalEvents.push(JSON.parse(evJson)),
    );
    const approvalText = approvalEvents
      .filter((e) => e.type === 'delta' && e.kind === 'text')
      .map((e) => e.delta)
      .join('');
    assert.ok(approvalText.includes('allow-once'), `expected allow-once in: ${approvalText}`);
    assert.equal(seen[0].kind, 'approval');

    const questionEvents = [];
    await session.send(
      JSON.stringify({
        prompt: 'need_question',
        policy: { permissionMode: 'approval-required', planMode: false },
      }),
      (evJson) => questionEvents.push(JSON.parse(evJson)),
    );
    const questionText = questionEvents
      .filter((e) => e.type === 'delta' && e.kind === 'text')
      .map((e) => e.delta)
      .join('');
    assert.ok(
      questionText.includes('interaction_sqlite'),
      `expected interaction_sqlite in: ${questionText}`,
    );
    assert.equal(seen[1].kind, 'question');

    // Trigger ACP -32002 session-not-found error mapping.
    await assert.rejects(
      () =>
        session.send(
          JSON.stringify({
            prompt: 'trigger_32002',
            policy: { permissionMode: 'approval-required', planMode: false },
          }),
          () => {},
        ),
      (err) => err instanceof PigcodeAgentError && err.sessionNotFound === true,
    );

    await session.dispose();
  } finally {
    await runtime.shutdown(1000);
    rmSync(profileDir, { recursive: true, force: true });
    rmSync(workDir, { recursive: true, force: true });
  }
});

test('interrupt unblocks a turn waiting on onInteraction', async () => {
  const profileDir = withTempDir('pigcode-napi-cancel-');
  const workDir = withTempDir('pigcode-napi-cwd-');
  const runtime = new AgentRuntime({ profileDir });
  try {
    let resolveGotRequest;
    const gotRequest = new Promise((r) => {
      resolveGotRequest = r;
    });

    const session = await runtime.createSession(
      'acp',
      JSON.stringify({
        cwd: workDir,
        policy: { permissionMode: 'approval-required', planMode: false },
        launchConfig: mockAcpLaunchConfig('wait_cancel'),
      }),
      (reqJson) => resolveGotRequest(JSON.parse(reqJson)),
    );

    const runId = 'run_cancel_1';
    const turnPromise = session.send(
      JSON.stringify({
        runId,
        prompt: 'wait_cancel',
        policy: { permissionMode: 'approval-required', planMode: false },
      }),
      () => {},
    );

    const req = await gotRequest;
    assert.equal(req.kind, 'approval');

    await session.interrupt(runId);

    // After interrupt, either the adapter rejects with Interrupted or completes with stopReason=cancelled.
    try {
      const outcome = JSON.parse(await turnPromise);
      assert.equal(outcome.stopReason, 'cancelled');
    } catch (err) {
      assert.ok(err instanceof PigcodeAgentError);
    }

    assert.equal(
      runtime.resolveInteraction(req.requestId, JSON.stringify({ decision: 'allow-once' })),
      false,
    );

    await session.dispose();
  } finally {
    await runtime.shutdown(1000);
    rmSync(profileDir, { recursive: true, force: true });
    rmSync(workDir, { recursive: true, force: true });
  }
});

test('sweepOrphanedProcesses terminates a real detached sleeper process recorded in snapshot', async (t) => {
  if (process.platform === 'win32') {
    t.skip('POSIX start-time probe uses ps in this test');
    return;
  }
  const profileDir = withTempDir('pigcode-napi-sweep-');
  const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], {
    detached: true,
    stdio: 'ignore',
  });
  child.unref();
  try {
    const startEpochSec = Math.floor(Date.now() / 1000);
    writeFileSync(
      join(profileDir, 'agent-processes.json'),
      JSON.stringify({
        version: 1,
        updatedAt: new Date().toISOString(),
        processes: [
          {
            pid: child.pid,
            startTimeSecs: startEpochSec,
            pgid: child.pid,
            command: process.execPath,
            agentId: 'acp',
            recordedAt: new Date().toISOString(),
          },
        ],
      }),
    );

    const report = await sweepOrphanedProcesses(profileDir, 1500);
    const killed = [...report.terminatedGracefully, ...report.killedForcibly];
    assert.ok(killed.includes(child.pid), `expected pid ${child.pid} terminated, got ${JSON.stringify(report)}`);
  } finally {
    try {
      process.kill(-child.pid, 'SIGKILL');
    } catch {
      // Already exited.
    }
    rmSync(profileDir, { recursive: true, force: true });
  }
});

test('PIGCODE_AGENT_NATIVE_PATH loads explicit .node binary in a clean child process', () => {
  const nodeFile = readdirSync(pkgDir).find((f) => f.endsWith('.node'));
  assert.ok(nodeFile, 'expected compiled .node binary in package directory');
  const out = execFileSync(
    process.execPath,
    [
      '-e',
      `const { AgentRuntime } = require(${JSON.stringify(resolve(pkgDir, 'index.js'))});
       const os = require('node:os'), fs = require('node:fs'), path = require('node:path');
       const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pigcode-override-'));
       const rt = new AgentRuntime({ profileDir: dir, sweepOrphansOnStart: false });
       console.log(rt.listAdapters().length);
       rt.shutdown(500).then(() => fs.rmSync(dir, { recursive: true, force: true }));`,
    ],
    {
      env: { ...process.env, PIGCODE_AGENT_NATIVE_PATH: resolve(pkgDir, nodeFile), NODE_ENV: 'development' },
      encoding: 'utf8',
    },
  );
  assert.equal(out.trim(), '7');
});
