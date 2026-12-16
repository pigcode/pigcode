# 手册更新和跨会话复核

[十个故障案例](reuse.json)取自本仓库已经合入特性分支的修复。每条记录包含故障问法、处理结论、修复提交、回归测试位置和复测步骤。问题与复测说明由开发时整理，均可公开。适用范围以修复提交为准，未推断发行版本号。

## 自动复查

[主机集成测试](../../crates/pigcode-host/tests/kb_e2e_loop/reuse.rs)核对题集指纹，创建临时手册和会话，再依次走目标选择、差异预览、确认更新。每个问题使用同一项目中新建的独立会话，计时从发出问题开始，到打开原段并核对结论、修复提交、测试依据和复测步骤为止。最后逐字节核对复查没有改变库里的文件。

默认测试直接检查第一条候选。另一个可选测试使用本地模型，要求模型实际选出正确结论且引用可重开。两个测试都要求至少 8 道题在 120 秒内通过。自动结果可用于发现排序、误引和回执问题。评估真人能否复用经验，还需要未参与原故障处理的人独立计时，并选用其未见过的故障。

## 关联文件与复核提醒

同一题集还用于核对[知识复核](../../README.md#复核关联代码的笔记)。测试在临时 Git 项目中按题集给定的相对路径创建样例文件，把十篇更新后的手册分别关联到对应文件。第一次运行只修改三篇手册共用的文件，第二次运行一起修改其余文件。每次都从另一会话提问，检查命中原段、修复提交和提醒范围。待复核资料应只显示原文，不启动模型。最后比较全部笔记的文件名和字节内容。

`REVIEW_REPLAY` 输出本次变化的文件数、预期待复核数和实际提醒数。这里使用模拟 Agent 产生文件变化，主机调度、Git 快照、手机端角色和问答接口均经过实际调用。测试不会修改题集引用的源码。

在端侧仓库根目录运行以下命令。

```sh
cargo test --locked -p pigcode-kb --test manual --test review
cargo test --locked -p pigcode-host --test kb_e2e_loop turns::review
cargo test --locked -p pigcode-desktop ui::kb::tests::review
(cd apps/mobile/app && flutter test --no-pub test/kb/kb_review_test.dart)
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
