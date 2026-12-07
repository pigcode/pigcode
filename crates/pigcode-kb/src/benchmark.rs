//! Standardized 10,000-line (~500 KB) mixed CJK/English stress document generator for
//! Desktop (`--scene kb-10k-bench`) and Mobile (Flutter) Gate 0 performance benchmarking (LP-5).

use serde::{Deserialize, Serialize};

/// Verifiable structural statistics of a generated benchmark document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StressDocStats {
    pub line_count: usize,
    pub byte_len: usize,
    pub heading_count: usize,
    pub wikilink_count: usize,
    pub table_count: usize,
    pub code_fence_count: usize,
    pub image_embed_count: usize,
}

/// Generated benchmark document along with its deterministic structural counts.
#[derive(Debug, Clone)]
pub struct StressDoc {
    pub markdown: String,
    pub stats: StressDocStats,
}

const TOPICS: &[(&str, &str, &str)] = &[
    (
        "原生行内 Live Preview 投影引擎",
        "live-preview-projection",
        "架构/投影引擎",
    ),
    (
        "跨块选区与统一 Undo 命令栈",
        "cross-block-undo-stack",
        "编辑/事务栈",
    ),
    (
        "中文 IME Preedit 冻结与偏移映射",
        "ime-preedit-freeze",
        "输入法/中文拼音",
    ),
    (
        "虚拟化块流视口与高度估算缓存",
        "virtualized-block-viewport",
        "性能/虚拟滚动",
    ),
    (
        "知识库分库物理索引与双链重构",
        "kb-index-and-wikilink",
        "存储/索引隔离",
    ),
    (
        "手机端单连接 DeltaTextInputClient 桥接",
        "mobile-delta-input-bridge",
        "手机端/纯Dart",
    ),
    (
        "GFM 表格转义管道符与单元格编辑",
        "gfm-table-inline-cell",
        "语法/表格",
    ),
    (
        "YAML Frontmatter 隔离与强类型笔记属性",
        "frontmatter-note-type",
        "格式/元数据",
    ),
];

const CODE_LANGS: &[&str] = &["rust", "dart", "toml", "sql", "json"];

/// Generates the canonical 10,000-line (~500 KB) mixed CJK/English stress document required by
/// KB Gate 0 LP-5:
/// - Exactly 10,000 lines (~500 KB UTF-8)
/// - 200 headings (H1–H4)
/// - >= 500 wikilinks (plain, heading anchor, block ref, and aliased variants)
/// - 40 GFM tables (with CJK headers, inline wikilinks, and escaped `\|`)
/// - 80 fenced code blocks (mixed languages + periodic Mermaid blocks)
/// - 50 standalone image embeds (`![[assets/bench-fig-XX.png]]`)
pub fn generate_stress_document_10k() -> StressDoc {
    generate_stress_document(10_000)
}

/// Generates a deterministic mixed CJK/English benchmark document targeting `target_lines` lines.
/// When `target_lines == 10_000`, emits the exact canonical LP-5 benchmark distribution.
pub fn generate_stress_document(target_lines: usize) -> StressDoc {
    let target_lines = target_lines.max(20);
    let mut lines: Vec<String> = Vec::with_capacity(target_lines + 64);

    let mut heading_count = 0usize;
    let mut wikilink_count = 0usize;
    let mut table_count = 0usize;
    let mut code_fence_count = 0usize;
    let mut image_embed_count = 0usize;

    // Isolated YAML frontmatter (8 lines)
    lines.push("---".to_string());
    lines.push("id: kb-gate0-stress-10k".to_string());
    lines.push("title: Pigcode 知识库万行行内实时预览压测文档".to_string());
    lines.push("type: benchmark".to_string());
    lines.push("tags:".to_string());
    lines.push("  - kb/gate0".to_string());
    lines.push("  - perf/10k".to_string());
    lines.push("---".to_string());
    lines.push(String::new());

    // Scale section budget smoothly for both 10,000 lines and smaller test sizes.
    let section_count = if target_lines == 10_000 {
        200
    } else {
        (target_lines / 50).clamp(1, 200)
    };

    for s in 1..=section_count {
        let (title_zh, slug, tag) = TOPICS[(s - 1) % TOPICS.len()];
        let heading_prefix = match s {
            1 => "#",
            _ if s % 20 == 1 => "##",
            _ if s % 5 == 0 => "###",
            _ => "####",
        };
        lines.push(format!(
            "{heading_prefix} 第 {s:03} 节：{title_zh} ({slug}) 🚀"
        ));
        heading_count += 1;
        lines.push(String::new());

        // Primary mixed CJK/English paragraph with 3 wikilinks, inline styles, emoji & nested tag.
        let next_s = (s % section_count) + 1;
        lines.push(format!(
            "评估 **{title_zh}**（*Live Preview*）：[[adr/{slug}#约束|决策-{s:03}]]、[[notes/s-{next_s:03}#^b{s:03}]]、[[glossary/术语]]，==高亮==、~~删~~、`utf8` 与 #{tag} ✨。"
        ));
        wikilink_count += 3;
        lines.push(String::new());

        // Secondary paragraph with inline math, standard link (URL fragment must not trigger #tag), and code.
        lines.push(format!(
            "复杂度 $T(n) = O(k \\log n)$，见 [文档](https://pigcode.dev/{slug}#b-{s})，目标 `< 8 ms` / `< 16 ms`。"
        ));
        lines.push(String::new());

        // Task & nested list items every section
        let checked = if s % 2 == 0 { "x" } else { " " };
        lines.push(format!("- [{checked}] 验证第 {s:03} 节任务框与 Undo 栈"));
        lines.push(format!("  - 子项：**粗体** 与 [[refs/r-{s:03}|索引]]"));
        wikilink_count += 1;
        lines.push(String::new());

        // Callout every 5 sections (40 callouts)
        if s % 5 == 2 {
            let fold = if s % 10 == 2 { "+" } else { "-" };
            lines.push(format!("> [!note]{fold} 注意 #{s:03}"));
            lines.push(
                "> Preedit 态冻结 `conceal`，详见 [[adr/0002#ime|IME 规约]]。".to_string(),
            );
            wikilink_count += 1;
            lines.push(String::new());
        }

        // GFM Table: exact 40 tables when section_count == 200 (s % 5 == 0)
        if s % 5 == 0 {
            lines.push("| 指标维度 | 目标阈值 | 验证方式 | 备注说明 |".to_string());
            lines.push("| :--- | :---: | :--- | ---: |".to_string());
            lines.push(
                "| 首帧打开 | `< 150 ms` | [[bench/first-frame\\|首帧测试]] | 含 `a\\|b` 转义竖线 |"
                    .to_string(),
            );
            lines.push(format!(
                "| 中文键入 p99 | `< 8 ms` | 虚拟化块流 `virtual_rows` | 章节 #{s:03} |"
            ));
            lines.push(format!(
                "| 跨块 Undo | `100% 一致` | 随机编辑序列属性测试 | `revision={s}` |"
            ));
            table_count += 1;
            wikilink_count += 1;
            lines.push(String::new());
        }

        // Code Fence: exact 80 code fences when section_count == 200 (s % 5 == 1 || s % 5 == 3)
        if s % 5 == 1 || s % 5 == 3 {
            let lang = CODE_LANGS[code_fence_count % CODE_LANGS.len()];
            lines.push(format!("```{lang}"));
            lines.push(format!("// Benchmark snippet #{s:03} ({slug})"));
            lines.push(format!(
                "pub fn benchmark_section_{s:03}(utf8_offset: usize) -> usize {{"
            ));
            lines.push(format!(
                "    let note_tag = \"#not_a_tag_in_code/{slug}\"; // length check"
            ));
            lines.push("    utf8_offset.saturating_add(note_tag.len())".to_string());
            lines.push("}".to_string());
            lines.push("```".to_string());
            code_fence_count += 1;
            lines.push(String::new());
        }

        // Image Embed: exact 50 image embeds when section_count == 200 (s % 4 == 0)
        if s % 4 == 0 {
            image_embed_count += 1;
            lines.push(format!(
                "![[assets/bench-fig-{image_embed_count:02}.png]]"
            ));
            lines.push(String::new());
        }

        // Periodic block math & mermaid blocks (for visual variety without altering code_fence_count)
        if s % 25 == 0 {
            lines.push("$$".to_string());
            lines.push(format!(
                "\\Delta_{{frame}}({s}) = \\sum_{{i=1}}^{{k}} t_{{layout}}(b_i) < 8\\text{{ ms}}"
            ));
            lines.push("$$".to_string());
            lines.push(String::new());
        }

        // Add calibrated prose lines per section to hit target ~500 KB and ~10,000 lines evenly.
        let desired_lines_so_far = (target_lines.saturating_sub(2)) * s / section_count;
        let mut p_idx = 0usize;
        while lines.len() < desired_lines_so_far {
            p_idx += 1;
            if p_idx % 2 == 1 {
                lines.push(format!(
                    "段落 {s:03}.{p_idx:02}：Pigcode 知识库本地 Markdown 事实源与原生 Live Preview 样本 `b_{s}_{p_idx}`。"
                ));
            } else {
                lines.push(String::new());
            }
        }
    }

    // Pad or trim to hit exact `target_lines` without breaking multi-line structures.
    while lines.len() < target_lines {
        let idx = lines.len() + 1;
        lines.push(format!("补充压测行 {idx:05}：混合 CJK/ASCII 压测基准行。"));
    }
    if lines.len() > target_lines {
        lines.truncate(target_lines);
    }

    let markdown = lines.join("\n");
    let stats = StressDocStats {
        line_count: lines.len(),
        byte_len: markdown.len(),
        heading_count,
        wikilink_count,
        table_count,
        code_fence_count,
        image_embed_count,
    };

    StressDoc { markdown, stats }
}
