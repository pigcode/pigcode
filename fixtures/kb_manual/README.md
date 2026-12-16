# 手册更新和跨会话复核

[十个故障案例](reuse.json)取自本仓库已经合入特性分支的修复。每条记录包含故障问法、处理结论、修复提交、回归测试位置和复测步骤。问题与复测说明由开发时整理，均可公开。适用范围以修复提交为准，未推断发行版本号。

## 自动复查

[主机集成测试](../../crates/pigcode-host/tests/kb_e2e_loop/reuse.rs)核对题集指纹，创建临时手册和会话，再依次走目标选择、差异预览、确认更新。每个问题使用同一项目中新建的独立会话，计时从发出问题开始，到打开原段并核对结论、修复提交、测试依据和复测步骤为止。最后逐字节核对复查没有改变库里的文件。

默认测试直接检查第一条候选。另一个可选测试使用本地模型，要求模型实际选出正确结论且引用可重开。两个测试都要求至少 8 道题在 120 秒内通过。自动结果可用于发现排序、误引和回执问题。评估真人能否复用经验，还需要未参与原故障处理的人独立计时，并选用其未见过的故障。

在端侧仓库根目录运行以下命令。

```sh
cargo test --locked -p pigcode-kb --test manual
cargo test --locked -p pigcode-host --test kb_e2e_loop turns::manual -- --nocapture
cargo test --locked -p pigcode-desktop ui::kb::tests::manual
(cd apps/mobile/app && flutter test --no-pub test/kb/kb_manual_test.dart)
```

在 Apple Silicon Mac 上，使用单独的测试配置目录准备[本地模型](../../README.md#问当前库)，再执行以下命令。测试会在临时配置中使用同一份已校验权重，请与日常应用配置分开，并让临时目录和权重位于同一文件系统。

```sh
export PIGCODE_ASK_TEST_PROFILE="/path/to/test-profile"
cargo test --locked -p pigcode-host --test kb_e2e_loop turns::manual -- --ignored --nocapture --test-threads=1
```

输出中的 `REUSE_ROW` 记录每题耗时和原文核对结果，`REUSE_SCORE` 给出通过数。复查未通过时，`REUSE_MISS` 会输出测试库的候选和模型判断。请勿用真实私有正文替换公开题集或把含有敏感内容的测试日志提交到仓库。
