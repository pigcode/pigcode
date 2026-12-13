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

## 验证发布包

桌面和 CLI 发布包都附带同版本的 CEF 引擎。运行包内的 `pigcode --json browser-check` 会在临时配置目录中启动引擎，打开本地测试页、点击按钮、回应页面的 JavaScript 提示框并核对页面更新。JSON 结果包含实际引擎路径。macOS 桌面包中的 CLI 位于 `Pigcode.app/Contents/MacOS/pigcode`。

macOS 的清理进程需要使用内层 `Pigcode Browser Engine.app` 的路径。Chromium 在退出时只传入进程类型和临时目录后缀，缺少这一路径时会把外层 `Pigcode.app` 当成浏览器。辅助程序仅为缺少该参数的清理进程补充路径，保留 Chromium 自身的目录校验和删除逻辑。

运行 `python3 scripts/smoke-cef-release.py dist` 可同时检查桌面包和命令行包。macOS 上该脚本还会在命令返回后等待引擎文件的硬链接数恢复到启动前的水平，以发现异步清理失败。

Linux 提供 Debian 安装包，系统安装会把 Chromium 沙箱助手放在 root 所有的目录中。在限制非特权用户命名空间的桌面系统上使用该安装包。解压版可在支持 Chromium 用户命名空间沙箱的环境中使用。

## 浏览器操作与接入

在「设置 → 桌面与浏览器」中可以指定托管 Chrome 的可执行文件或远端 Chromium 的 CDP 地址。每次接入均由当前运行发起，用户先确认连接，再选择具体标签页。可用来源如下。

| 来源 | 入口 | 授权结束后的行为 |
| --- | --- | --- |
| 本机 Chrome | `browser_attach_chrome` 默认使用本机 Chrome 144+ 已启用的远程调试 | 断开所选标签页的连接 |
| 托管 Chrome | `source: "managed_chrome"` 和 HTTP(S) 启动网址 `url` | 关闭本次启动的浏览器并清除临时配置 |
| 远端 CDP | `source: "remote_cdp"` 使用宿主设置中的 HTTP(S) 发现地址或浏览器级 WS(S) 地址 | 断开连接，远端浏览器继续运行 |

这些来源均将授权限定在所选标签页及其当前站点。远端发现沿用宿主配置的主机、端口和协议。无图形界面的宿主可在配置目录的 `browser-settings.json` 中设置 `managedChromeBinary` 和 `remoteCdpUrl`。

`browser_run` 支持对最新快照引用执行 `hover`、`double_click`、`fill` 和 `select`。用 `wait` 等待文字或 CSS 选择器出现，用 `dialog` 回应网页的确认框或提示框。命中验证码、密码、动态口令或付款提示时，运行会停在该动作之前并请求人工处理。用户明确交还后需要重新观察。

浏览器快照中，原生无障碍节点的 `source` 为 `ax`，可点击自定义 `div` 的补充引用为 `dom`。可见标签关联隐藏复选框时，`source` 为 `label`，`checked` 反映复选框的实际状态。把该 `refId` 作为 `click` 的 `ref_id` 即可点击标签。操作前会重新核对标签关联、可用状态和鼠标命中位置。

`click` 和 `double_click` 都可指定 `button`（`left`、`middle`、`right`）以及 `modifiers`（`Alt`、`Control`、`Meta`、`Shift` 的组合）。省略这两个字段时执行普通左键操作。

`press_key` 向当前焦点发送按键。`{"action":"press_key","key":"Shift+ArrowLeft"}` 会派发带 Shift 标志的左方向键，也可通过 `modifiers` 数组指定修饰键。`scroll` 可用最新快照的 `ref_id` 定向到具体面板。例如 `{"action":"scroll","ref_id":"<refId>","delta_y":160}` 会在核实引用和命中位置后派发滚轮。`delta_x` 和 `delta_y` 使用 CSS 像素，至少指定一个。

`browser_run` 默认在主页面导航后交还控制。若批次还有动作，回执中的 `stoppedReason` 为 `navigation`，`completedSteps` 是已完成步数，`stoppedBeforeAction` 是首个未执行动作的零基下标。请在新页面重新获取快照和元素引用。需要在导航后继续执行已知观察步骤时，可显式传入 `stopOnNavigation: false`。如果主页面导航在 2 秒内仍未提交，批次会交还控制。

Computer Use 和 Browser Use 的调用地址由宿主按运行分别签发，随该运行结束失效。工具参数无需传入 `threadId` 或 `runId`。桌面审批、动作审计和截图附件使用宿主提供的身份。
