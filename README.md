# Pigcode

本地原生多主机 Coding Agent 桌面工作台、无界面 Host CLI 与手机端伴侣（Rust + Rune + Flutter，MIT 开源）。

> 原 Electron + TypeScript 版本已冻结归档至 [`pigcode/pigcode-electron`](https://github.com/pigcode/pigcode-electron)。

## Workspace 结构

```text
.
├── Cargo.toml                 # Workspace 根配置与 Rune git rev / [patch.crates-io] 锁定
├── crates/
│   ├── pigcode-protocol/      # RPC、事件流、Noise 64 KiB 分片帧协议契约（唯一事实源）
│   ├── pigcode-host/          # 无界面宿主内核库与 `pigcode` CLI 二进制
│   ├── pigcode-client/        # 无 UI 依赖的多主机传输抽象与会话事件归约状态机
│   └── pigcode-terminal/      # 基于 alacritty_terminal + portable-pty 的终端网格状态机
├── apps/
│   ├── desktop/               # 基于 anomalyco/rune + rune-kit 的原生 GPU 桌面端 UI 壳
│   └── mobile/                # Flutter 手机端伴侣（占位）
└── scripts/
    └── check-rune-pins.py     # 校验 Rune 依赖与全部 [patch.crates-io] 使用相同 URL 与 rev
```

## 快速开始

```bash
# 校验 Rune pin 一致性
python3 scripts/check-rune-pins.py

# 全 Workspace 编译检查与单元测试
cargo check --workspace
cargo test --workspace

# 运行无界面 Host CLI
cargo run -p pigcode-host -- --help

# 运行 Rune 桌面端（窗口模式）
cargo run -p pigcode-desktop

# Rune Headless 截图验证
cargo run -p pigcode-desktop -- --snap /tmp/pigcode-desktop.png
```

## macOS Computer Use 后台输入

从 `computer_windows` 取得后台应用的 `windowId`，在 `computer_run` 中指定它。用窗口截图执行 `click_image`，或通过 AX 元素引用操作控件时，宿主从引用取出已绑定的窗口。目标已处于前台、窗口已经变化或无法核实接收窗口时，批次会停止。坐标点击、拖拽和键盘事件只发给已核实的目标进程，用户可以继续在另一个应用打字和移动鼠标。

`click` 和 `scroll` 可以显式给坐标，也可以使用该窗口最近一次的定向指针位置。分开的鼠标按下和释放请合并为 `click` 或 `drag`。应用启动使用后台请求，`computer_focus_app` 只核实应用是否已经处于前台。

操作导致目标取得前台时，如果原应用的进程身份仍一致，且期间没有真人按键、点击、拖动、滚动或新的前台归属，宿主会尝试恢复原应用。出现焦点冲突后先检查动作回执和页面状态，再决定是否重试。

## macOS Computer Use 输入自测

本机可以运行记录投递的原生单测，覆盖鼠标、滚轮、拖拽、Unicode、修饰键、按下／释放和前台保护。单测的 Quartz 投递入口连接到记录器。

```sh
cargo test --locked -p pigcode-computer-use-native --lib macos::
```

会启动前台应用、激活窗口、点击系统授权框或发送系统级输入的 GUI 套件，应在专用 macOS 图形测试虚机内，通过 `scripts/check-macos-input-qa.py -- <测试命令> [参数...]` 启动。启动器在客机内声明 `PIGCODE_QA_DEDICATED_GUEST=1`，检查同时核对 Apple 虚拟化硬件标识。独立配置目录、副屏和临时用户数据目录仍可共享同一套系统输入。

验收后台输入时，在前台测试编辑器持续输入固定标记，同时向后台目标发送另一组操作。核对两边文本和选区、前台窗口的失焦事件、按键的按下／释放以及动作期间的系统指针位置。只采集测试夹具自己的输入。

## License

MIT — see [LICENSE](./LICENSE).
