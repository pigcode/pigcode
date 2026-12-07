//! Sample Knowledge Base catalog, slash-command templates, and rich Gate 0 showcase document.

/// A note entry in the in-memory PoC Knowledge Base vault (used for `[[` completion,
/// `on_link_hover` preview cards, and `![[note]]` embed previews).
#[derive(Debug, Clone)]
pub struct KbNoteSummary {
    pub path: &'static str,
    pub title: &'static str,
    pub tags: &'static [&'static str],
    pub excerpt: &'static str,
}

/// A `/` slash command template offered inside the Live Preview editor.
#[derive(Debug, Clone)]
pub struct SlashTemplate {
    pub command: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub insert_markdown: &'static str,
}

/// Candidate item displayed in the unified `[[` / `/` completion popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbPopupItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub badge: &'static str,
    pub insert_text: String,
    pub is_wikilink: bool,
}

pub const SAMPLE_NOTES: &[KbNoteSummary] = &[
    KbNoteSummary {
        path: "adr/0002-native-live-preview",
        title: "ADR-0002 双端全原生行内 Live Preview",
        tags: &["#架构/决策", "#编辑器"],
        excerpt: "桌面端（Rune）与手机端（Flutter）拒绝 WebView 与分栏过渡，采用四层同构架构与共享 JSON 黄金夹具，通过 LP-1~LP-6 硬门禁后进入全量业务开发。",
    },
    KbNoteSummary {
        path: "adr/0003-structured-kb-format",
        title: "ADR-0003 Pigcode 自有结构化知识库格式",
        tags: &["#架构/格式", "#知识库"],
        excerpt: "以规范化 Markdown + YAML Frontmatter + 稳定 BlockId 为本地事实源，无锁支持双链、任务项、Callout、GFM 表格与嵌入块。",
    },
    KbNoteSummary {
        path: "adr/0004-cross-platform-boundary",
        title: "ADR-0004 存储与跨端边界约定",
        tags: &["#架构/跨端", "#移动端"],
        excerpt: "桌面端复用 Rust pigcode-kb 内核，手机端保持纯 Dart 零 FFI，通过 fixtures/kb_live_preview 12 组黄金夹具锁死语义 100% 一致。",
    },
    KbNoteSummary {
        path: "research/ime-preedit-guard",
        title: "中文 IME Preedit 冻结防护策略",
        tags: &["#IME", "#门禁/LP-1"],
        excerpt: "在 TextEdit::preedit().is_some() 期间冻结 conceal 与 replace_ranges 投影集合，拦截 Enter/Esc/方向键避免误拆块或触发补全弹窗。",
    },
    KbNoteSummary {
        path: "research/virtual-rows-d1",
        title: "策略 D-1 虚拟化分块视口方案",
        tags: &["#性能", "#门禁/LP-5"],
        excerpt: "非活跃块通过 El::virtual_rows + memo 渲染静态富文本，仅活跃块挂载 text_input，实现万行文档首帧 < 150ms、键入 p99 < 8ms。",
    },
    KbNoteSummary {
        path: "guides/keyboard-shortcuts",
        title: "编辑器快捷键与跨块选区规范",
        tags: &["#交互", "#门禁/LP-3"],
        excerpt: "支持跨块 ↑/↓ 视觉 X 对齐、拖拽与 Shift 跨块连续选区、⌘A 全选、⌘C/⌘X 无损 Markdown 复制与跨块统一 ⌘Z/⇧⌘Z 撤销重做。",
    },
];

pub const SLASH_TEMPLATES: &[SlashTemplate] = &[
    SlashTemplate {
        command: "/h1",
        title: "一级标题",
        description: "插入 `# ` 标题块",
        insert_markdown: "# ",
    },
    SlashTemplate {
        command: "/h2",
        title: "二级标题",
        description: "插入 `## ` 小节标题",
        insert_markdown: "## ",
    },
    SlashTemplate {
        command: "/task",
        title: "任务复选框",
        description: "插入可点击勾选的任务项 `- [ ] `",
        insert_markdown: "- [ ] ",
    },
    SlashTemplate {
        command: "/callout",
        title: "折叠 Callout",
        description: "插入 `> [!note]+` 语义提示块",
        insert_markdown: "> [!note]+ 提示\n> 在此处记录架构关键结论",
    },
    SlashTemplate {
        command: "/table",
        title: "GFM 表格",
        description: "插入支持单元格编辑的 3 列对照表",
        insert_markdown: "| 项目 | 状态 | 备注 |\n| --- | --- | --- |\n| 门禁 | 进行中 | 原生表格 |",
    },
    SlashTemplate {
        command: "/code",
        title: "围栏代码块",
        description: "插入带 13 色语法高亮的 Rust 代码块",
        insert_markdown: "```rust\nfn main() {}\n```",
    },
    SlashTemplate {
        command: "/embed",
        title: "嵌入笔记或图片",
        description: "插入 `![[...]]` 实时预览嵌入块",
        insert_markdown: "![[adr/0002-native-live-preview]]",
    },
    SlashTemplate {
        command: "/math",
        title: "LaTeX 公式块",
        description: "插入 `$$ ... $$` 块级数学公式",
        insert_markdown: "$$\nE = mc^2\n$$",
    },
    SlashTemplate {
        command: "/mermaid",
        title: "Mermaid 图表块",
        description: "插入 Mermaid 流程图围栏块",
        insert_markdown: "```mermaid\nflowchart LR\n  A[解析] --> B[投影]\n```",
    },
];

/// Looks up a sample vault note by exact path, basename, or heading-stripped wikilink target.
#[must_use]
pub fn lookup_note(raw_target: &str) -> Option<&'static KbNoteSummary> {
    let base = raw_target
        .split('|')
        .next()
        .unwrap_or(raw_target)
        .split('#')
        .next()
        .unwrap_or(raw_target)
        .trim();
    if base.is_empty() {
        return None;
    }
    let lower = base.to_lowercase();
    SAMPLE_NOTES.iter().find(|n| {
        n.path.eq_ignore_ascii_case(base)
            || n.title.to_lowercase().contains(&lower)
            || n.path
                .rsplit('/')
                .next()
                .is_some_and(|leaf| leaf.eq_ignore_ascii_case(base))
    })
}

/// Filters `[[` wikilink candidates by query string.
#[must_use]
pub fn filter_wikilink_candidates(query: &str) -> Vec<KbPopupItem> {
    let q = query.trim().to_lowercase();
    SAMPLE_NOTES
        .iter()
        .filter(|n| {
            q.is_empty()
                || n.path.to_lowercase().contains(&q)
                || n.title.to_lowercase().contains(&q)
                || n.tags.iter().any(|t| t.to_lowercase().contains(&q))
        })
        .map(|n| KbPopupItem {
            id: format!("wiki:{}", n.path),
            title: n.title.to_owned(),
            subtitle: n.path.to_owned(),
            badge: "笔记",
            insert_text: format!("[[{}|{}]]", n.path, n.title),
            is_wikilink: true,
        })
        .collect()
}

/// Filters `/` slash command candidates by query string.
#[must_use]
pub fn filter_slash_candidates(query: &str) -> Vec<KbPopupItem> {
    let q = query.trim().to_lowercase();
    SLASH_TEMPLATES
        .iter()
        .filter(|cmd| {
            q.is_empty()
                || cmd.command.trim_start_matches('/').contains(&q)
                || cmd.title.to_lowercase().contains(&q)
                || cmd.description.to_lowercase().contains(&q)
        })
        .map(|cmd| KbPopupItem {
            id: format!("slash:{}", cmd.command),
            title: format!("{} · {}", cmd.command, cmd.title),
            subtitle: cmd.description.to_owned(),
            badge: "块模板",
            insert_text: cmd.insert_markdown.to_owned(),
            is_wikilink: false,
        })
        .collect()
}

/// Rich Gate 0 showcase document exercising all 12 core Markdown syntaxes in Live Preview.
pub const DEMO_SHOWCASE_MARKDOWN: &str = r#"---
title: Pigcode 知识库 · 原生 Live Preview 门禁演示
tags: [架构/知识库, 门禁/Gate0, Rune]
status: active
updated: 2026-12-07
---

# Pigcode 原生行内 Live Preview 架构验证

欢迎体验 **Rust + Rune GPU 原生** 知识库编辑器：光标离开时自动收起语法符号，点击任意位置单帧展开源码编辑。支持 *斜体强调*、~~废弃方案~~、==核心亮点==、`El::conceal` 与行内公式 $E = mc^2$，以及中文与 Emoji 🚀 混排。

## 1. 双链、标签与悬浮预览

参考核心决策 [[adr/0002-native-live-preview|ADR-0002 原生编辑器]] 与 [[research/ime-preedit-guard|IME 冻结防护]]，也可以直接跳转 [[research/virtual-rows-d1]] 或访问 [Rune 渲染引擎](https://github.com/anomalyco/rune)。当前归档标签：#架构/决策 #门禁/LP-1

- [x] 完成 `El::virtual_rows + memo` 虚拟化块流（策略 D-1）
- [x] 验证中文 IME Preedit 冻结与零越界偏移映射
- [ ] 点击此任务框直接反转源码并测试 ⌘Z 统一撤销

> 引用块通过 `LineFill::left_bar` 绘制连续左侧竖线，光标步入时自动露出淡化 `> ` 标记。

> [!note]+ 折叠提示块（Callout）
> 点击标题栏可即时折叠或展开本提示块；点击正文区域可原地编辑源码，同时保留语义色左侧竖条与统一 Undo 记录。

## 2. 原生 GFM 表格（单元格直编 + 源码切换）

| 验收维度 | 桌面端目标 | 实现原语 |
| --- | --- | --- |
| LP-1 中文 IME | Preedit 零漂移 | `El::conceal` + 冻结策略 |
| LP-2 点击激活 | 首帧 < 8 ms | `Tx::text_offset_at` + 映射器 |
| LP-5 万行性能 | p99 < 8 ms | `El::virtual_rows` + `memo` |

## 3. 代码高亮、数学公式与嵌入预览

```rust
/// 策略 D-1：仅活跃块挂载 text_input，非活跃块走 memo 静态富文本
pub fn project_active_block(source: &str, caret: usize) -> usize {
    source.floor_char_boundary(caret.min(source.len()))
}
```

![[assets/architecture-overview.png]]

![[adr/0003-structured-kb-format]]

$$
\mathrm{latency}_{p99} = \inf \{ x \mid F(x) \ge 0.99 \} < 8\text{ ms}
$$

```mermaid
flowchart LR
  Doc[DocumentBuffer] --> Proj[project_block]
  Proj --> VR[El::virtual_rows]
  VR --> TI[Active text_input]
```
"#;
