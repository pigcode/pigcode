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
│   ├── pigcode-kb/            # Markdown 笔记、双链、检索、数据视图、历史记录与导入
│   ├── pigcode-client/        # 无 UI 依赖的多主机传输抽象与会话事件归约状态机
│   └── pigcode-terminal/      # 基于 alacritty_terminal + portable-pty 的终端网格状态机
├── apps/
│   ├── desktop/               # 基于 anomalyco/rune + rune-kit 的原生 GPU 桌面端 UI 壳
│   └── mobile/                # Flutter 手机端伴侣，支持知识库浏览、编辑和离线草稿
└── scripts/
    └── check-rune-pins.py     # 校验 Rune 依赖与全部 [patch.crates-io] 使用相同 URL 与 rev
```

## 知识库

第一次使用可以把 [小团队发布手册](examples/knowledge-base) 整个目录复制到自己的笔记目录，保留隐藏的 `.pigcode-kb` 文件夹。挂载这份副本后，打开 [从这里开始](examples/knowledge-base/从这里开始.md)，跟着六篇示例笔记试用双链、任务看板和日记。

在桌面端左侧打开「知识库」，点击左上角的库名或「选择知识库」。先选定保存笔记的主机，再选择适合现有资料的方式。

| 你想做什么 | 入口 | 对磁盘的影响 |
| --- | --- | --- |
| 从空白开始 | 新建知识库 | 创建笔记目录和 `.pigcode-kb/manifest.json`。 |
| 继续维护项目中的 Markdown | 挂载已有本地目录 | 直接使用原目录。浏览和检索不会改写原笔记，编辑会写回原文件。 |
| 从 Obsidian 或 Markdown 导出目录迁入 | 导入外部知识库 | 只读扫描来源，在新目录生成副本。导入完成后可查看跳过的文件和警告。 |

点击文件树上方的「＋」新建笔记。顶部大标题就是文件名，改名时可同步更新双链。在正文输入 `[[部署手册]]` 引用其他笔记。同名时用 `[[运维/部署手册|部署步骤]]` 指定路径。用 `[[运维/部署手册#回滚]]` 跳到标题，或在段落末尾添加 `^check` 后用 `[[运维/部署手册#^check]]` 引用该段。

### 查找与保存

| 操作 | macOS | Windows / Linux |
| --- | --- | --- |
| 快速搜索笔记 | ⌘O | Ctrl+O |
| 在当前笔记中查找 | ⌘F | Ctrl+F |
| 下一处 / 上一处 | Enter / Shift+Enter | Enter / Shift+Enter |
| 新建笔记 | ⌘N | Ctrl+N |
| 立即保存 | ⌘S | Ctrl+S |
| 关闭当前标签 | ⌘W | Ctrl+W |

快速搜索支持标题、别名、相对路径和正文。输入 `发布 #运维` 可在带有 `运维` 或 `运维/生产` 等子标签的笔记里查找“发布”。按 Tab 切换当前库与全部主机，按上下键选择，按 Enter 打开。当前笔记内查找也能匹配尚未保存的文字。

停止输入约半秒后自动保存。如果另一个设备或外部编辑器已经更新了文件，先查看差异，再选择「保留本地」「采用远端」或「另存副本」。不确定时可先另存副本，两份内容都会保留。保存失败时，保留标签页并点击「重试保存」。

改名或移动笔记后，书签会跟到新路径。若要撤销改名，在右栏打开「版本历史」，先查看差异。点击「回滚」只恢复所选笔记，点击「整组回滚」可同时恢复自动改写的引用。若旧文件名已被另一篇笔记占用，恢复会停止。给占用旧文件名的笔记改名后即可重试。若改名后又写了新内容，可在历史中找到回滚前的备份。

手机端配对后从底栏进入知识库。断网时可以打开最近缓存的笔记并继续写作。重连原主机后会提交离线草稿，版本冲突时在原目录另存带时间的副本。卸载应用或清理应用数据前，先确认没有待同步的草稿。

### 让 Agent 使用笔记

打开「⋯ → 知识库设置与管理 → Agent」。只想让一个项目使用时，关闭「全局启用」，在「关联项目」里选择同一主机上的项目。启用全局访问后，该主机上的所有项目都能使用这座知识库。

- **只读**允许检索和阅读。
- **审批写入**会在写入前展示变更。批量审批时可取消勾选部分操作。
- **自动写入**允许普通写入。删除笔记、修改笔记类型或数据视图、超过批量阈值的更改仍需要审批。计划模式下只允许读取。

在会话输入框输入 `@note:` 选择笔记，或从笔记菜单选择「发送到会话」。把讨论结果整理成笔记时，使用「沉淀到知识库」，核对目标、文件名和正文后再保存。

## 添加 Agent

打开「设置 → Agent」，核对目标主机，点击「添加 Agent」。新主机默认启用 Codex 和 Claude。缺少 CLI 时仍可先填写配置，安装和登录后才能使用对应能力。同一类型可以添加多次，选择独立目录或共享登录的方式取决于驱动。fx 实例共享所在主机的登录。

| 类型 | 所选主机上的依赖 |
| --- | --- |
| Codex、Claude | 各自的 CLI。Codex 可通过 Shadow Home 共享会话并隔离登录 |
| Antigravity | 支持 ACP 的 `agy`。Google 账号、Gemini Enterprise、Gemini API Key 与 Agent Platform 按实例配置 |
| OpenCode | 使用 1.14.19 以上的 1.x、2.0.18 以上的 2.x 或外部服务。留空服务地址会在主机本地启动服务。旧 ACP 实例保持原通道 |
| Pi | 支持 RPC 的 Pi 0.84.3+。需要审批时，由 Pi 自身的扩展机制转交工具请求 |
| Muse Code | 支持 MSP v1 的 `muse serve`。在主机执行 `muse login` 或为实例填写 `META_API_KEY` |
| Grok Build | Node.js 22.13+ 与主机独立安装的 Cursor SDK 1.x。程序路径填写 Node.js 可执行文件，登录凭据独立于现有 Cursor 应用 |
| 更多 | fx、Kiro CLI V3、官方 ACP 目录及本地 ACP 命令。目录准备可能下载第三方程序，请先核对来源和许可证 |

### 通过 ACP 添加其他 Agent

展开「更多类型与 ACP 扩展」。可以搜索目录，也可以输入完整的目录 ID。核对版本、来源、许可证和安装方式后，再点「准备安装」。主机会校验目录条目，二进制程序先下载到暂存目录，确认名称与 ID 后才启用。暂存结果 15 分钟后失效。已添加的目录项可直接查看。内置类型的别名会转到对应入口。

自管程序选择「本地命令」。每行一个参数，保留空格、引号和空参数。常见的密钥变量自动加密，自定义名称需要手动标记「密钥」。已保存的密钥留空保留，点击「清除」才移除。删除本地实例不会卸载用户的程序。

### 使用范围与删除

实例 ID 保存后固定，同一主机内不区分大小写查重。两台主机可以使用相同的 ID。停用实例会保留设置。在实例详情的「项目启停」中可为每个项目选择「跟随主机」「启用」或「停用」，不会改变项目的默认模型。项目设置只影响后续请求。

重置 Codex、Claude 会恢复主机 CLI 配置。重置其他新建的可选默认项会隐藏它们。删除额外实例前，请先改选引用它的默认模型、Bot、定时任务与子代理。有关联历史的 ID 继续保留。只清理该实例独占的托管目录和凭据，取消登录可在同一实例中重试。

桌面和手机上的新会话已有草稿时，主机更换默认实例不会替用户改选账号。如果原实例被停用或删除，请重新选择，再发送保留的文字和附件。桌面的模型收藏和推理强度按主机区分。旧收藏会作为各主机的初始列表保留。

OpenCode 的应用内更新只提供同一主版本的兼容版本。若需从 1.x 更换到 2.x，请在主机上单独完成迁移。外部服务、自管 ACP 命令和 Grok Build 使用的 Node.js 由用户自行更新。

### Claude 长会话

每个 Claude 实例可单独配置自动压缩阈值，支持 100000 至 1000000 个 token。留空沿用 CLI 默认值。主机通过 [Claude Code 的环境变量](https://code.claude.com/docs/en/env-vars) 传递阈值，不会修改终端的全局设置。

空闲会话默认使用「返回时提示」。普通 Claude 会话达到 20 万 token 且提示缓存到期后，可选择压缩或保留上下文。「到期前自动」为可选的测试功能，调用原生压缩会消耗额度。只有收到明确的缓存写入时长时，主机才会在到期前两分钟内尝试一次。会话被切换、停用、归档或有新任务时跳过。主机重启后不会补跑。Bot 和子代理不自动执行此操作。

### 添加独立 ChatGPT 账号

在添加页选择 Codex。「登录 Codex」使用所选主机现有的 CLI 并新建独立登录目录。「手动配置」可指定程序、目录、Shadow Home 或网关。

需要单独安装官方程序时，选择「改用 ChatGPT 账号」，填写名称并点击「添加并登录」。主机会在自己的配置目录下载 [Codex 0.166.0 官方发行包](https://github.com/openai/codex/releases/tag/rust-v0.166.0)，校验大小和 SHA-256，再调用 Codex 登录。支持 macOS、Linux、Windows 的 x64 和 ARM64 主机。下载或登录失败后，可在同一实例中重试。托管账号共用程序，各自使用独立的 `CODEX_HOME`。删除账号会清理它独占的托管目录，保留程序和系统 CLI。

### Grok Build 的可选依赖

只有使用 Grok Build 的主机才需要安装 [Cursor SDK](https://www.npmjs.com/package/@cursor/sdk)。Pigcode 不分发 SDK，端侧编译不依赖 Node.js。将下方路径替换为目标主机的实际配置目录，也可以通过主机环境变量 `PIGCODE_GROK_SDK_DIR` 指定单独的 npm 安装前缀。

```sh
npm install --prefix "<主机配置目录>/tools/grok-build" @cursor/sdk@1.5.5 zod@4
```

在实例详情登录 Grok Build，或将 `CURSOR_API_KEY` 作为密钥变量保存。SDK 提供自动审核和完整访问，无法逐条将工具审批交给主机。需要逐条审批或限定工具列表的任务请选择支持相应权限的类型。SDK 运行在独立进程中，按实例隔离登录目录。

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
