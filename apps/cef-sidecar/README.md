# Pigcode CEF 156 OSR Sidecar (`pigcode-cef-engine`)

独立构建的 Chromium Embedded Framework（CEF 156，`proprietary_codecs=false`）离屏渲染（OSR）Sidecar，为 `pigcode-desktop` 工作台「浏览器」页签和 `pigcode-host` `builtin:browser-use` 提供真实完整的 Chromium 浏览、中文 IME、零端口 CDP（`SendDevToolsMessage`）及双 Profile 隔离能力。

> 采用独立 `[workspace]`（未纳入根 `Cargo.toml` members），避免默认 `cargo test --workspace` 在无 CEF 缓存环境中下载 ~300 MB 预编译框架；根仓 `pigcode-browser-engine` 仅定义零 `unsafe` 的跨进程 IPC 协议与发现/拉起入口。

## 跨平台本地构建与安装

- **macOS**：`./apps/cef-sidecar/scripts/install-local.sh`
  - 以 `--release` 编译 `pigcode-cef-engine` 与 `pigcode-cef-engine-helper`，组装 `Pigcode Browser Engine.app`（含 `Chromium Embedded Framework.framework` 与 5 个 `LSUIElement=1` Helper `.app` 包），Ad-hoc 签名并安装至 `~/Library/Application Support/Pigcode/browser-engine/current/Pigcode Browser Engine.app`。
- **Linux**：`./apps/cef-sidecar/scripts/install-linux.sh`
  - 构建并安装至 `${XDG_DATA_HOME:-$HOME/.local/share}/pigcode/browser-engine/current/pigcode-cef-engine`。
- **Windows**：`powershell -ExecutionPolicy Bypass -File .\apps\cef-sidecar\scripts\install-windows.ps1`
  - 构建并安装至 `%LOCALAPPDATA%\Pigcode\browser-engine\current\pigcode-cef-engine.exe`（通过 Windows Named Pipe 零端口本地 IPC 通信）。

安装完成后，`pigcode-desktop` 与 `pigcode-host` 会自动发现并按需拉起该引擎，也支持通过 `PIGCODE_CEF_ENGINE_BIN` 环境变量显式指定可执行文件路径。

## 商业授权合规

- 仅使用官方标准开源构建（`proprietary_codecs=false`，无 H.264/AAC 专利编解码器）；
- 以独立动态 Sidecar 进程隔离，通过本地 `0o600` Unix Socket / Named Pipe 与主进程通信，无任何 GPL/AGPL/FSL 依赖。
