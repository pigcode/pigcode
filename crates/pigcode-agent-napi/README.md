# `@pigcode/agent-native`

Prebuilt, ABI-stable Node-API (N-API v9) bindings for [`pigcode-agents`](../pigcode-agents).

## Features

- Exposes all 7 built-in Pigcode coding agent adapters (`acp`, `claude`, `codex`, `cursor`, `muse`, `opencode`, `pi`).
- Runs all subprocess and blocking I/O on a dedicated Rust Tokio multi-thread runtime (never blocks the Node/Electron event loop).
- Zero-`unsafe` process-tree isolation and crash-recovery orphan sweeping via `<profileDir>/agent-processes.json`.
- Non-blocking `onInteraction` / `resolveInteraction` approval and question bridge backed by `oneshot::channel` (cancels cleanly on `interrupt` and `shutdown`).
- Structured `PigcodeAgentError` mapping (with `code`, `retryable`, `sessionNotFound`, `nativeSessionId`, `protocolCode`).
- Prebuilt platform packages for `darwin-arm64`, `darwin-x64`, `win32-x64-msvc`, and `linux-x64-gnu` (no Rust toolchain required for consumers).

## Electron Packaging & Process Isolation

- Load `@pigcode/agent-native` inside a dedicated Electron `utilityProcess` rather than the Electron main process for crash isolation.
- Because `dlopen` cannot load `.node` binaries directly from inside an ASAR archive, ensure your `electron-builder` config includes:

  ```json
  {
    "asarUnpack": ["**/*.node"]
  }
  ```

- On macOS GUI launches, call `await captureLoginShellPath()` and pass it as `shellPath` in `new AgentRuntime({ profileDir, shellPath })` so Homebrew/npm/cargo/bun CLIs are discoverable without mutating `process.env.PATH`.

## Local Cross-Repository Development

In non-production mode (`NODE_ENV !== 'production'`), you can point the loader at a locally compiled `.node` binary:

```bash
PIGCODE_AGENT_NATIVE_PATH=/abs/path/to/agent-native.darwin-arm64.node node your-app.js
```

Build and test locally from `crates/pigcode-agent-napi`:

```bash
pnpm install
pnpm run build
pnpm run dto:check
pnpm test
```

## License

MIT
