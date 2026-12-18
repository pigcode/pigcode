'use strict';

const path = require('node:path');

const ERROR_PREFIX = 'PIGCODE_AGENT_ERROR:';

function loadNativeBinding() {
  const overridePath = process.env.PIGCODE_AGENT_NATIVE_PATH;
  if (overridePath && overridePath.trim() !== '' && process.env.NODE_ENV !== 'production') {
    return require(path.resolve(overridePath.trim()));
  }
  return require('./binding.js');
}

const native = loadNativeBinding();

class PigcodeAgentError extends Error {
  constructor(payload, options) {
    super(payload.message, options);
    this.name = 'PigcodeAgentError';
    this.code = payload.code;
    this.retryable = Boolean(payload.retryable);
    this.sessionNotFound = Boolean(payload.sessionNotFound);
    this.nativeSessionId = payload.nativeSessionId ?? null;
    this.protocolCode = payload.protocolCode ?? null;
  }
}

function toPigcodeAgentError(err) {
  if (err instanceof PigcodeAgentError) {
    return err;
  }
  if (err && typeof err.message === 'string') {
    const idx = err.message.indexOf(ERROR_PREFIX);
    if (idx !== -1) {
      const rawJson = err.message.slice(idx + ERROR_PREFIX.length);
      try {
        const parsed = JSON.parse(rawJson);
        if (parsed && typeof parsed.code === 'string' && typeof parsed.message === 'string') {
          return new PigcodeAgentError(parsed, { cause: err });
        }
      } catch {
        // Fall through to the original native error when the payload is not valid JSON.
      }
    }
  }
  return err;
}

function wrapAsync(promise) {
  return promise.catch((err) => {
    throw toPigcodeAgentError(err);
  });
}

function wrapCallback(fn) {
  if (typeof fn !== 'function') {
    throw new TypeError('callback must be a function');
  }
  return (payloadJson) => {
    try {
      fn(payloadJson);
    } catch (err) {
      // Surface user callback errors on a separate microtask so native TSFN dispatch never aborts.
      queueMicrotask(() => {
        throw err;
      });
    }
  };
}

class AgentSession {
  constructor(raw) {
    this._raw = raw;
  }

  get sessionId() {
    return this._raw.sessionId;
  }

  get adapterId() {
    return this._raw.adapterId;
  }

  get nativeSessionId() {
    return this._raw.nativeSessionId;
  }

  get liveOnly() {
    return this._raw.liveOnly;
  }

  send(requestJson, onEvent) {
    return wrapAsync(this._raw.send(requestJson, wrapCallback(onEvent)));
  }

  interrupt(runId) {
    return wrapAsync(this._raw.interrupt(runId));
  }

  steer(requestJson) {
    return wrapAsync(this._raw.steer(requestJson));
  }

  compact(requestJson, onEvent) {
    return wrapAsync(this._raw.compact(requestJson, wrapCallback(onEvent)));
  }

  dispose() {
    return wrapAsync(this._raw.dispose());
  }
}

class AgentRuntime {
  constructor(options) {
    try {
      this._raw = new native.AgentRuntime(options);
    } catch (err) {
      throw toPigcodeAgentError(err);
    }
  }

  listAdapters() {
    return this._raw.listAdapters();
  }

  detect(adapterId, configJson) {
    return wrapAsync(this._raw.detect(adapterId, configJson));
  }

  listModels(adapterId, configJson, passive) {
    return wrapAsync(this._raw.listModels(adapterId, configJson, passive));
  }

  invalidateModelCache(adapterId, configJson) {
    try {
      this._raw.invalidateModelCache(adapterId, configJson);
    } catch (err) {
      throw toPigcodeAgentError(err);
    }
  }

  listCommands(adapterId, configJson) {
    return wrapAsync(this._raw.listCommands(adapterId, configJson));
  }

  createSession(adapterId, requestJson, onInteraction) {
    return wrapAsync(
      this._raw
        .createSession(adapterId, requestJson, wrapCallback(onInteraction))
        .then((rawSession) => new AgentSession(rawSession)),
    );
  }

  resolveInteraction(requestId, responseJson) {
    try {
      return this._raw.resolveInteraction(requestId, responseJson);
    } catch (err) {
      throw toPigcodeAgentError(err);
    }
  }

  shutdown(graceMs) {
    return wrapAsync(this._raw.shutdown(graceMs));
  }
}

function captureLoginShellPath() {
  return wrapAsync(native.captureLoginShellPath());
}

function sweepOrphanedProcesses(profileDir, graceMs) {
  return wrapAsync(native.sweepOrphanedProcesses(profileDir, graceMs));
}

module.exports = {
  AgentRuntime,
  AgentSession,
  PigcodeAgentError,
  captureLoginShellPath,
  sweepOrphanedProcesses,
  toPigcodeAgentError,
};
