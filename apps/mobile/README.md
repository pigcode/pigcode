# Pigcode 手机端（Flutter）

Pigcode 手机端伴侣采用 Dart 3.12+ / Flutter 3.44+ Pub Workspace 架构，与 `crates/pigcode-protocol` 保持唯一事实源对齐，通过局域网直连或 `pigcode/relay` 端到端加密通道连接主机，在受限伴侣角色下提供配对、项目与会话浏览、实时流式输出、发起/中断运行及审批/提问交互。

## Workspace 分层结构

```text
apps/mobile/
├── pubspec.yaml                       # Dart 3.12+ Pub Workspace 根（含锁定 pubspec.lock）
├── analysis_options.yaml              # 共享静态分析与 Lint 规则
├── packages/
│   ├── pigcode_protocol_dart/         # [纯 Dart，零外部依赖] export_schema 生成的 v1 模型与常量
│   └── pigcode_transport/             # [纯 Dart] Noise IK、双向 64 KiB 分片、中继/LAN 与 RPC 传输层
└── app/                               # [Flutter 3.44+] 手机端伴侣应用壳
```

## 协议同步与漂移校验

`packages/pigcode_protocol_dart/lib/` 下的全部模型与常量由 Rust `pigcode-protocol` 统一导出，**切勿手改生成文件**：

```bash
cd ../..
cargo run -p pigcode-protocol --bin export_schema
cargo run -p pigcode-protocol --bin export_schema -- --check
```

## 本地依赖与验证

```bash
# 在 pigcode/apps/mobile 目录解析全部 Workspace 依赖
flutter pub get

# 协议包静态检查与跨语言黄金夹具测试
cd packages/pigcode_protocol_dart && dart analyze && dart test

# 传输包静态检查与测试
cd ../pigcode_transport && dart analyze

# Flutter 手机端壳静态检查
cd ../app && flutter analyze
```
