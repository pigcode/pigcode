# Pigcode CEF 156 OSR Sidecar (`pigcode-cef-engine`)

独立构建的 Chromium Embedded Framework（CEF 156，`proprietary_codecs=false`）离屏渲染（OSR）Sidecar，为 `pigcode-desktop` 工作台「浏览器」页签和 `pigcode-host` `builtin:browser-use` 提供真实完整的 Chromium 浏览、中文 IME、零端口 CDP（`SendDevToolsMessage`）及双 Profile 隔离能力。

> 采用独立 `[workspace]`（未纳入根 `Cargo.toml` members），避免默认 `cargo test --workspace` 在无 CEF 缓存环境中下载 ~300 MB 预编译框架；根仓 `pigcode-browser-engine` 仅定义零 `unsafe` 的跨进程 IPC 协议与发现/拉起入口。

## macOS 本地构建与安装

```bash
./apps/cef-sidecar/scripts/install-local.sh
```

脚本会：
1. 以 `--release` 编译 `pigcode-cef-engine` 与 `pigcode-cef-engine-helper`（首次运行由 `cef-dll-sys` 自动下载官方 CEF 156.4.0 到 `~/.local/share/cef`）；
2. 组装 `Pigcode Browser Engine.app`（含 `Chromium Embedded Framework.framework` 与 5 个 `LSUIElement=1` macOS Helper `.app` 包）；
3. Ad-hoc 签名并安装至：
   `~/Library/Application Support/Pigcode/browser-engine/current/Pigcode Browser Engine.app`。

安装完成后，`pigcode-desktop` 与 `pigcode-host` 会自动发现并按需拉起该引擎，也支持通过 `PIGCODE_CEF_ENGINE_BIN` 环境变量显式指定可执行文件路径。

## 商业授权合规

- 仅使用官方标准开源构建（`proprietary_codecs=false`，无 H.264/AAC 专利编解码器）；
- 以独立动态 Sidecar 进程隔离，通过本地 `0o600` Unix Socket / Named Pipe 与主进程通信，无任何 GPL/AGPL/FSL 依赖。
