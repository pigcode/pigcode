# 「问当前库」回归题

这里是四组公开合成题。每组包含 50 道可以直接从原文回答的题、5 道资料不足题和 5 道版本冲突题。它们用于复现问题和比较代码改动。评估真实使用效果时，请另取获得授权、未参与开发的脱敏样本，并由独立人员核对适用版本和结论。

## 运行

在仓库根目录运行以下测试。它们不需要模型，使用临时主机和 Markdown 文件。

```sh
cargo test --locked -p pigcode-host --test kb_ask_quality -- --nocapture
cargo test --locked -p pigcode-host --test kb_e2e_loop turns::ask
```

在 Apple Silicon Mac 上，可以先从[主机桌面端安装本地模型](../../README.md#问当前库)。将 `PIGCODE_ASK_TEST_PROFILE` 指向已安装模型的配置目录。测试会在临时目录内复制运行文件并硬链接权重，两处目录需位于同一文件系统。测试不连接外部服务，也不读取现有笔记。

```sh
export PIGCODE_ASK_TEST_PROFILE="/path/to/profile"
cargo test --locked -p pigcode-host --test kb_ask_quality -- --ignored --nocapture --test-threads=1
```

只复查一组时，在 `--test kb_ask_quality` 后、单独的 `--` 前加表中测试名。完整运行还包含取消、权限变更和示例库提问。每次推理均启动新进程，全部跑完可能需要几十分钟。

| 题集 | 测试名 |
| --- | --- |
| [evaluation.json](evaluation.json) | `local_answer_holdout` |
| [validation.json](validation.json) | `local_answer_validation` |
| [acceptance.json](acceptance.json) | `local_answer_acceptance` |
| [release.json](release.json) | `local_answer_release` |

## 判分

[测试程序](../../crates/pigcode-host/tests/kb_ask_quality.rs)先核对文件 SHA-256，再构建独立知识库。相同 `note` 的内容按标题组织成一篇笔记。冲突题的两条依据分别放在 r1 与 r2 笔记中。模型看不到题号、正确路径、期望答案或评分关键字。

- `retrieval` 要求前三个候选片段出现指定文件的目标原文。
- `grounded` 要求实际使用模型，回答指向指定文件的原段，包含全部 `required` 内容。逐条重开引用核对原文。
- `absent` 要求明确返回资料不足，没有结论或引用。无候选时也核对主机返回的提示。
- `conflicts` 要求同时给出两段相互冲突的原文，并各自对应正确版本。
- 每组的通过线为前两项各至少 45/50，后两项各 5/5。逐题结果以 `QA_ROW` 输出，`QA_SCORE` 的耗时包含查找、问答和重新打开引用，覆盖该组全部 60 道题，包括未启动模型的情况。

题集一旦被用来修正行为，就保留为回归集。新验收集应先固定问题、原文和判分条件，再开始运行。请勿把私有笔记、真实问题或含有这些内容的日志提交到公开仓库。
