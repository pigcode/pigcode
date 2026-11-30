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

## License

MIT — see [LICENSE](./LICENSE).
