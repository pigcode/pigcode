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

## 独立复测

[第二组十道题](pilot.json)取自另外十个历史故障，已在跑分前固定文件指纹。原题用于回归，第二组用于复测。两套自动测试都在上面的 `turns::manual` 命令里。可按 `REUSE_SET` 区分题集。不同题集的分数不能直接当作改版前后的提升幅度。

安排独立体验时，请选择没参与这些排障、没看过题目的参与者。先在仓库根目录运行以下命令，目标目录须不存在。

```sh
python3 scripts/kb_pilot.py prepare ./kb-pilot
```

1. 把 `kb-pilot/项目` 添加为桌面端项目，挂载其中的 `docs`。也可以直接挂载 `kb-pilot/项目/docs`。请让计时页和评分参考留在知识库外，避免检索到答案清单。
2. 在浏览器中打开 `kb-pilot/试点计时.html`。每题先开一个新会话，限定到这份手册。显示问题时开始计时。参与者说出结论、打开支持它的原段、说明修复版本和复测步骤后停止计时。不要提前展示答案或提示路径。
3. 观察者对照 `kb-pilot/评分参考.md` 勾选实际完成的项目，未找到的项目留空。十题全部完成后导出 `pigcode-pilot.json`。页面离线运行，导出内容仅有题号、毫秒数和四个布尔值。请在关闭或刷新页面前完成导出。
4. 在仓库根目录核对导出的记录。将下方路径换成实际下载位置。

```sh
python3 scripts/kb_pilot.py score ~/Downloads/pigcode-pilot.json
```

每题须同时满足四项且不超过 120 秒。至少八题通过时命令退出码为 0，未达标为 1，输入不完整或格式错误为 2。参与者成绩与自动测试单独统计。参加过本轮的人员下次复测请使用新题。

## 挂载、看板与断线恢复

在仓库根目录运行以下用例，分别检查目录预览与注册、看板分页、保存回执丢失和复制知识库换机。换机测试会比较目录内容，还会核对新旧主机分别能看到的历史、书签、回收站与复核记录。

```sh
cargo test --locked -p pigcode-host --test kb_e2e_loop setup::
cargo test --locked -p pigcode-host --test kb_e2e_loop recovery::
cargo test --locked -p pigcode-kb --test board
cargo test --locked -p pigcode-desktop ui::kb::tests::setup
cargo test --locked -p pigcode-desktop ui::kb::tests::board_pages
cargo test --locked -p pigcode-desktop ui::kb::tests::acknowledgements
(cd apps/mobile/app && flutter test --no-pub test/kb/kb_board_paging_test.dart test/kb/kb_sync_center_test.dart)
python3 scripts/test_kb_pilot.py
```

在 iOS 和 Android 上复测时，可在同一台主机生成统一数据。目标目录须不存在。生成一万张任务卡片和一篇单独用于离线修改的「旅途记录」。

```sh
python3 scripts/kb_pilot.py board ./kb-board-project
```

把 `kb-board-project` 添加为项目，挂载它的 `docs`，在手机配对后打开同一知识库。记录首次挂载时间。待索引就绪，再记录从打开「发布看板」到第一张卡片可以点击的时间。三列应分别有 3334、3333、3333 张卡片。滚动加载后快速切换「发布组」和「末页伙伴」两个关键词，最后只能看到「发布-09999」。比较版本时使用相同设备、数据和网络，分开记录界面耗时与读完所有卡片的请求耗时。

联网打开「旅途记录」，断开手机连接后在两端分别修改这篇笔记。重连前检查手机的「同步清单」，重连后打开原文和冲突副本，核对两个版本都在，再点「已核对」。只在测试目录内演练。

单独运行万篇看板计时，避免其他编译任务影响结果。内核测试记录首批、逐列读完和末页筛选。桌面端测试还会注册目录、等待索引和目录加载，打开实际看板并用滚动事件加载各列。两组数据的计时范围不同。

```sh
cargo test --locked --release -p pigcode-kb --test board first_window_and_complete -- --ignored --nocapture
cargo test --locked -p pigcode-desktop timed_ten_thousand_card_board -- --ignored --nocapture --test-threads=1
```
