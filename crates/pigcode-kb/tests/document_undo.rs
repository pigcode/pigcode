//! Property/sequence tests for `DocumentBuffer` cross-block edits, incremental parsing parity,
//! lossless Markdown serialization, unified Undo/Redo roundtrips, and CJK/emoji UTF-8 safety.

use pigcode_kb::{
    BlockKind, DocPos, DocSelection, DocumentBuffer, ViewMode, clamp_to_char_boundary,
    project_block,
};

/// Minimal deterministic PRNG (xorshift64*) so property tests are 100% reproducible without
/// pulling external crates.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

fn assert_incremental_matches_full_reparse(doc: &DocumentBuffer) {
    let serialized = doc.to_markdown();
    let fresh = DocumentBuffer::from_markdown(&serialized);
    assert_eq!(doc.frontmatter(), fresh.frontmatter());
    assert_eq!(
        doc.blocks().len(),
        fresh.blocks().len(),
        "incremental block count diverged from full reparse for:\n{serialized:?}"
    );
    for (idx, (inc, full)) in doc.blocks().iter().zip(fresh.blocks().iter()).enumerate() {
        assert_eq!(
            inc.raw, full.raw,
            "block[{idx}].raw diverged from full reparse"
        );
        assert_eq!(
            inc.kind, full.kind,
            "block[{idx}].kind diverged from full reparse for raw={:?}",
            inc.raw
        );
        assert_eq!(
            inc.inline, full.inline,
            "block[{idx}].inline diverged from full reparse for raw={:?}",
            inc.raw
        );
    }
}

#[test]
fn lossless_roundtrip_edge_cases() {
    let samples = [
        "",
        "\n",
        "\n\n\n",
        "# 单行标题",
        "# 带尾部换行\n",
        "---\nid: 1\n---",
        "---\nid: 1\n---\n",
        "---\nid: 1\n---\n\n",
        "---\nid: 1\ntags: [a, b]\n---\n\n# 标题\n\n第一段 🚀\n\n```rust\nfn x() {}\n```\n",
        "---\n---\n# 空 Frontmatter",
        "---\n未闭合分隔符\n段落",
        "| 列1 | 列2 |\n| --- | :---: |\n| [[a\\|b]] | `c\\|d` |",
        "> [!tip]- 折叠\n> 第一行\n> > 嵌套行",
        "```rust\nlet unclosed = true;",
        "$$\nE = mc^2\n$$",
        "Line1\r\nLine2\r\n",
    ];

    for sample in samples {
        let doc = DocumentBuffer::from_markdown(sample);
        assert_eq!(
            doc.to_markdown(),
            sample,
            "lossless roundtrip failed for sample: {sample:?}"
        );
    }
}

#[test]
fn split_merge_cross_block_delete_and_undo_redo() {
    let initial = "# 标题一\n\n第一段 **粗体** 内容。\n- [ ] 待办任务\n- [x] 已完成\n\n尾段 🚀。";
    let mut doc = DocumentBuffer::from_markdown(initial);
    assert_eq!(doc.to_markdown(), initial);

    // 1. Split paragraph block in the middle of CJK text.
    let p_id = doc.blocks()[2].id;
    let split_offset = "第一段 ".len();
    let after_split = doc
        .split_block(DocPos::new(p_id, split_offset))
        .expect("split should succeed");
    assert_eq!(doc.blocks()[2].id, p_id, "top half keeps original BlockId");
    assert_eq!(doc.blocks()[2].raw, "第一段 ");
    assert_eq!(doc.blocks()[3].raw, "**粗体** 内容。");
    assert_eq!(after_split, DocPos::new(doc.blocks()[3].id, 0));
    assert_incremental_matches_full_reparse(&doc);

    // 2. Merge back with previous block.
    let merged_pos = doc
        .merge_with_previous(doc.blocks()[3].id)
        .expect("merge succeeds")
        .expect("has previous block");
    assert_eq!(merged_pos, DocPos::new(p_id, split_offset));
    assert_eq!(doc.to_markdown(), initial);
    assert_incremental_matches_full_reparse(&doc);

    // 3. Toggle task checkbox and verify Undo restores `[ ]`.
    let task_id = doc.blocks()[3].id;
    let checked = doc.toggle_task_checkbox(task_id).expect("toggle task");
    assert!(checked);
    assert_eq!(doc.block(task_id).unwrap().raw, "- [x] 待办任务");

    // 4. Cross-block selection extraction & deletion across heading -> paragraph -> task -> done.
    let sel = DocSelection::new(
        DocPos::new(doc.blocks()[0].id, "# ".len()),
        DocPos::new(doc.blocks()[4].id, "- [x] ".len()),
    );
    let copied = doc.extract_markdown(sel).expect("extract markdown");
    assert_eq!(
        copied,
        "标题一\n\n第一段 **粗体** 内容。\n- [x] 待办任务\n- [x] "
    );

    let after_del = doc.delete_selection(sel).expect("cross-block delete");
    assert_eq!(doc.blocks()[0].raw, "# 已完成");
    assert_eq!(after_del, DocPos::new(doc.blocks()[0].id, "# ".len()));
    assert_incremental_matches_full_reparse(&doc);

    // 5. Undo step by step back to exact initial bytes.
    let mut history_forward = vec![doc.to_markdown()];
    while doc.can_undo() {
        let _restored_sel = doc.undo();
        assert_incremental_matches_full_reparse(&doc);
        history_forward.push(doc.to_markdown());
    }
    assert_eq!(doc.to_markdown(), initial);

    // 6. Redo step by step back to final state.
    let final_expected = history_forward[0].clone();
    while doc.can_redo() {
        let _restored_sel = doc.redo();
        assert_incremental_matches_full_reparse(&doc);
    }
    assert_eq!(doc.to_markdown(), final_expected);
}

#[test]
fn grouped_transaction_undo_and_abort() {
    let initial = "第一行\n第二行";
    let mut doc = DocumentBuffer::from_markdown(initial);

    doc.begin_transaction("batch_insert");
    let p0 = doc.first_pos();
    let p1 = doc
        .replace_selection(DocSelection::collapsed(p0), "**加粗** ")
        .unwrap();
    let _p2 = doc
        .replace_selection(DocSelection::collapsed(p1), "[[笔记|别名]] ")
        .unwrap();
    doc.commit_transaction();

    assert_eq!(doc.undo_len(), 1);
    assert_eq!(doc.to_markdown(), "**加粗** [[笔记|别名]] 第一行\n第二行");

    doc.undo();
    assert_eq!(doc.to_markdown(), initial);
    doc.redo();
    assert_eq!(doc.to_markdown(), "**加粗** [[笔记|别名]] 第一行\n第二行");

    // Abort transaction reverts cleanly without pushing onto undo stack.
    let undo_before = doc.undo_len();
    doc.begin_transaction("aborted");
    let end = doc.last_pos();
    doc.replace_selection(DocSelection::collapsed(end), "\n临时行")
        .unwrap();
    assert!(doc.to_markdown().ends_with("临时行"));
    doc.abort_transaction();
    assert_eq!(doc.undo_len(), undo_before);
    assert_eq!(doc.to_markdown(), "**加粗** [[笔记|别名]] 第一行\n第二行");
}

#[test]
fn table_cell_editing_escapes_pipes_and_undoes() {
    let initial = "| 列1 | 列2 |\n| :--- | ---: |\n| 原值 | 备注 |";
    let mut doc = DocumentBuffer::from_markdown(initial);
    let table_id = doc.blocks()[0].id;
    assert!(matches!(doc.blocks()[0].kind, BlockKind::Table { .. }));

    doc.update_table_cell(table_id, Some(0), 0, "新值 | 含竖线")
        .expect("update table cell");
    assert_eq!(
        doc.blocks()[0].raw,
        "| 列1 | 列2 |\n| :--- | ---: |\n| 新值 \\| 含竖线 | 备注 |"
    );
    if let BlockKind::Table { table } = &doc.blocks()[0].kind {
        assert_eq!(table.rows[0][0].text, "新值 | 含竖线");
        assert_eq!(table.rows[0][1].text, "备注");
    } else {
        panic!("expected Table block after cell edit");
    }

    doc.undo();
    assert_eq!(doc.to_markdown(), initial);
}

#[test]
fn property_random_cross_block_edits_undo_redo_byte_exact() {
    let initial = "\
---
id: prop-test-01
title: 随机跨块编辑属性测试
---

# 第一章：中文 🚀 Emoji

普通段落含 **粗体**、*斜体*、[[目标#节|别名]] 与 #标签/子标签。

- [ ] 待办 A
  - [x] 已完成 B

> [!warning]+ 折叠提示
> 引用正文 `a + b`

```rust
fn demo() -> usize { 42 }
```

| 名称 | 表达式 |
| :--- | :---: |
| 管道 | a\\|b |

$$
E = mc^2
$$";

    let snippets = [
        "",
        "中文",
        "🦀🚀✨",
        "\n",
        "\n\n",
        "**粗体**",
        "[[笔记|别名]]",
        "- [ ] 新任务\n",
        "> 引用行\n",
        "```rust\nlet a = 1;\n```\n",
        "~~~python\nx = 1\n~~~\n",
        "| A | B |\n| --- | --- |\n| 1 | 2 |\n",
        "$$\nx^2\n$$\n",
        "# 新标题 ",
        "\\*转义\\*",
        "#父/子 ",
    ];

    for seed in [1u64, 42, 2026, 99_999] {
        let mut rng = Rng::new(seed);
        let mut doc = DocumentBuffer::from_markdown(initial);
        let mut snapshots = vec![doc.to_markdown()];

        for step in 0..80 {
            let body_len = doc.body_byte_len();
            let raw_a = rng.gen_range(body_len + 1);
            let raw_b = rng.gen_range(body_len + 1);
            let pos_a = doc.body_offset_to_doc_pos(raw_a);
            let pos_b = doc.body_offset_to_doc_pos(raw_b);
            let sel = DocSelection::new(pos_a, pos_b);
            let snippet = snippets[rng.gen_range(snippets.len())];

            // Verify lossless extraction matches slicing body_markdown directly.
            let body_str = doc.body_markdown();
            let norm_a = doc.doc_pos_to_body_offset(pos_a).unwrap();
            let norm_b = doc.doc_pos_to_body_offset(pos_b).unwrap();
            let (s, e) = if norm_a <= norm_b {
                (norm_a, norm_b)
            } else {
                (norm_b, norm_a)
            };
            assert_eq!(doc.extract_markdown(sel).unwrap(), body_str[s..e]);

            let before_str = doc.to_markdown();
            let _caret = doc
                .replace_selection(sel, snippet)
                .expect("replace succeeds");
            let after_str = doc.to_markdown();

            // Verify incremental AST parity after every single random edit!
            assert_incremental_matches_full_reparse(&doc);

            // Verify projection invariants on every block in all 3 ViewModes!
            if step % 8 == 0 {
                for block in doc.blocks() {
                    for mode in [ViewMode::LivePreview, ViewMode::Source, ViewMode::Reading] {
                        let p = project_block(block, None, mode);
                        p.validate(&block.raw)
                            .unwrap_or_else(|e| panic!("seed={seed} step={step}: {e}"));
                    }
                }
            }

            if after_str != before_str {
                snapshots.push(after_str);
            }
        }

        // Undo ALL the way back to initial snapshot, asserting byte-exact equality at every step!
        for expected in snapshots.iter().rev().skip(1) {
            let restored = doc.undo();
            assert!(restored.is_some());
            assert_eq!(&doc.to_markdown(), expected, "seed={seed} undo mismatch");
            assert_incremental_matches_full_reparse(&doc);
        }
        assert!(!doc.can_undo());
        assert_eq!(doc.to_markdown(), initial);

        // Redo ALL the way forward, asserting byte-exact equality at every step!
        for expected in snapshots.iter().skip(1) {
            let restored = doc.redo();
            assert!(restored.is_some());
            assert_eq!(&doc.to_markdown(), expected, "seed={seed} redo mismatch");
            assert_incremental_matches_full_reparse(&doc);
        }
        assert!(!doc.can_redo());
    }
}

#[test]
fn cjk_and_emoji_utf8_boundary_safety() {
    let text = "中文测试 🚀👨‍👩‍👧‍👦 **粗体🔥** [[路径/中文#节|别名🎯]] ==高亮🎉== ~~删💡~~ `码⚡` $α+β$ #标签/中文";
    let mut doc = DocumentBuffer::from_markdown(text);
    let block_id = doc.blocks()[0].id;
    let raw_len = doc.blocks()[0].raw.len();

    // Probe EVERY SINGLE byte offset (including mid-UTF-8 continuation bytes!) without panic.
    for byte_off in 0..=(raw_len + 5) {
        let clamped = clamp_to_char_boundary(&doc.blocks()[0].raw, byte_off);
        assert!(doc.blocks()[0].raw.is_char_boundary(clamped));

        let pos = DocPos::new(block_id, byte_off);
        let sel = DocSelection::collapsed(pos);
        for mode in [ViewMode::LivePreview, ViewMode::Source, ViewMode::Reading] {
            let proj = doc
                .project_block(block_id, Some(sel), mode)
                .expect("projection succeeds");
            proj.validate(&doc.blocks()[0].raw)
                .unwrap_or_else(|e| panic!("byte_off={byte_off} mode={mode:?}: {e}"));
        }

        let _trigger = doc.completion_trigger_at(pos);
    }

    // Inserting at a mid-character byte offset clamps safely instead of panicking.
    let mid_emoji_offset = "中文测试 ".len() + 2; // Inside 4-byte 🚀
    assert!(!doc.blocks()[0].raw.is_char_boundary(mid_emoji_offset));
    let _pos = doc
        .replace_selection(
            DocSelection::collapsed(DocPos::new(block_id, mid_emoji_offset)),
            "插入",
        )
        .expect("clamped insert must not panic");
    assert!(doc.to_markdown().contains("插入🚀"));
    doc.undo();
    assert_eq!(doc.to_markdown(), text);
}

#[test]
fn completion_trigger_detection_wikilink_and_slash() {
    let doc = DocumentBuffer::from_markdown(
        "参考 [[adr/架构\n/callout\n已闭合 [[笔记]] 后\n```rust\n[[code\n```",
    );
    let b0 = doc.blocks()[0].id;
    let b1 = doc.blocks()[1].id;
    let b2 = doc.blocks()[2].id;
    let b3 = doc.blocks()[3].id;

    let t0 = doc
        .completion_trigger_at(DocPos::new(b0, doc.blocks()[0].raw.len()))
        .expect("wikilink trigger");
    assert_eq!(t0.kind, pigcode_kb::CompletionKind::Wikilink);
    assert_eq!(t0.query, "adr/架构");

    let t1 = doc
        .completion_trigger_at(DocPos::new(b1, doc.blocks()[1].raw.len()))
        .expect("slash trigger");
    assert_eq!(t1.kind, pigcode_kb::CompletionKind::Slash);
    assert_eq!(t1.query, "callout");

    assert!(
        doc.completion_trigger_at(DocPos::new(b2, doc.blocks()[2].raw.len()))
            .is_none(),
        "closed wikilink must not trigger completion"
    );
    assert!(
        doc.completion_trigger_at(DocPos::new(b3, doc.blocks()[3].raw.len()))
            .is_none(),
        "code fence must not trigger completion"
    );
}

#[test]
fn indexed_long_document_preserves_offsets_after_editing_moving_and_undo() {
    fn verify(doc: &DocumentBuffer) {
        let mut expected = 0;
        let mut headings = Vec::new();
        let mut embeds = Vec::new();
        for (i, block) in doc.blocks().iter().enumerate() {
            assert_eq!(doc.block_index(block.id), Some(i));
            assert_eq!(doc.block(block.id).unwrap().raw, block.raw);
            if matches!(block.kind, BlockKind::Heading { .. }) {
                headings.push(i);
            }
            if matches!(block.kind, BlockKind::EmbedBlock { .. }) {
                embeds.push(i);
            }
            for off in [0, block.raw.len() / 2, block.raw.len()] {
                let offset = clamp_to_char_boundary(&block.raw, off);
                let pos = DocPos::new(block.id, offset);
                assert_eq!(doc.doc_pos_to_body_offset(pos), Some(expected + offset));
                assert_eq!(doc.body_offset_to_doc_pos(expected + off), pos);
            }
            expected += block.raw.len() + 1;
        }
        assert_eq!(doc.heading_indices(), headings);
        assert_eq!(doc.embed_indices(), embeds);
        assert_eq!(doc.body_byte_len(), expected - 1);
        assert_eq!(doc.body_offset_to_doc_pos(usize::MAX), doc.last_pos());
    }
    let markdown = (0..10_000)
        .map(|i| {
            if i % 50 == 0 {
                format!("## 章节 {i}")
            } else if i % 71 == 0 {
                "![[图片.png]]".to_string()
            } else {
                format!("段落 {i} 📝")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut doc = DocumentBuffer::from_markdown(&markdown);
    verify(&doc);
    for i in [1, 63, 64, 127, 128, 255, 256, 5013, 9999] {
        let version = doc.version();
        let id = doc.blocks()[i].id;
        doc.replace_block_raw(id, "简短", None).unwrap();
        assert_eq!(doc.single_block_edit_since(version), Some(i));
        assert_eq!(doc.single_block_edit_since(version - 1), None);
    }
    verify(&doc);
    let version = doc.version();
    let id = doc.blocks()[5013].id;
    doc.replace_block_raw(id, "## 新标题", None).unwrap();
    assert_eq!(doc.single_block_edit_since(version), None);
    let version = doc.version();
    doc.replace_block_raw(id, "## 新标题和新的内容", None)
        .unwrap();
    assert_eq!(doc.single_block_edit_since(version), Some(5013));
    verify(&doc);
    let id = doc.blocks()[3000].id;
    doc.replace_block_raw(id, "# 拆成标题\n\n![[新图.png]]\n尾行", None)
        .unwrap();
    verify(&doc);
    doc.undo();
    verify(&doc);
    doc.redo();
    verify(&doc);
    let selected = DocSelection::new(
        DocPos::new(doc.blocks()[65].id, 0),
        DocPos::new(doc.blocks()[8265].id, 0),
    );
    doc.replace_selection(selected, "重排\n\n新段落").unwrap();
    verify(&doc);
    doc.undo();
    verify(&doc);
}

#[test]
fn source_lines_match_real_markdown_before_and_after_nested_edits() {
    fn verify(doc: &DocumentBuffer) {
        let source = doc.to_markdown();
        let lines = source.split('\n').collect::<Vec<_>>();
        assert_eq!(doc.source_line_count(), lines.len());
        for (index, line) in lines.iter().enumerate() {
            let pos = doc.source_line_start(index + 1);
            if index + 1 < doc.first_body_line() {
                assert!(pos.is_none());
                continue;
            }
            let pos = pos.unwrap();
            assert_eq!(doc.source_line(pos), Some(index + 1));
            assert_eq!(
                doc.block(pos.block_id).unwrap().raw[pos.utf8_offset..]
                    .split('\n')
                    .next(),
                Some(*line)
            );
        }
        assert!(doc.source_line_start(0).is_none());
        assert!(doc.source_line_start(lines.len() + 1).is_none());
    }
    let mut doc = DocumentBuffer::from_markdown(
        "---\nowner: 林\n---\n\n## 标题\n\n~~~rs\nfn main() {}\n~~~\n| 字 | 值 |\n|---|---|\n| x | 1 |\n\n结尾 🚀\n",
    );
    verify(&doc);
    let fence = doc
        .blocks()
        .iter()
        .find(|b| matches!(b.kind, BlockKind::CodeFence { .. }))
        .unwrap()
        .id;
    let before = doc.version();
    doc.replace_block_raw(fence, "~~~rs\n// ☁️\nfn main() {}\n~~~", None)
        .unwrap();
    verify(&doc);
    let (old, new) = doc.changed_blocks_since(before).unwrap();
    assert_eq!(old, new);
    let first = doc.blocks()[0].id;
    doc.replace_block_raw(first, "## 新章\n新段落", None)
        .unwrap();
    assert!(doc.changed_blocks_since(before).is_none());
    verify(&doc);
    doc.undo();
    verify(&doc);
    doc.undo();
    verify(&doc);
    doc.redo();
    verify(&doc);
    for source in [
        "",
        "---\nid: a\n---",
        "---\nid: a\n---\n",
        "正文\n\n",
        "文\n\n最后一行",
    ] {
        verify(&DocumentBuffer::from_markdown(source));
    }
}

#[test]
fn undoing_the_first_body_edit_restores_a_header_without_a_trailing_newline() {
    for header in ["---\nowner: 林\n---", "---\nowner: 林\n---\n"] {
        let mut doc = DocumentBuffer::from_markdown(header);
        let start = doc.blocks()[0].id;
        let lines = header.split('\n').count();
        assert_eq!(doc.source_line_count(), lines);
        let body = "正文 🌿";
        doc.replace_block_raw(start, body, None).unwrap();
        let written = format!("{}\n{body}", header.trim_end());
        assert_eq!(doc.to_markdown(), written);
        assert_eq!(doc.source_line_count(), 4);
        doc.sync_frontmatter(&written);
        doc.undo();
        assert_eq!(doc.to_markdown(), header);
        assert_eq!(doc.source_line_count(), lines);
        doc.redo();
        assert_eq!(doc.to_markdown(), written);
        doc.undo();
        doc.replace_selection(
            DocSelection::collapsed(DocPos::new(start, 0)),
            "第一段\n第二段",
        )
        .unwrap();
        assert_eq!(doc.source_line_count(), 5);
        doc.undo();
        assert_eq!(doc.to_markdown(), header);
    }
}

#[test]
fn reparsing_agrees_at_table_quote_alias_and_fence_boundaries() {
    // Each replacement is local. Repeated delimiters can turn a paragraph
    // into a table, or move the end of a code block past several neighbours.
    let pieces = [
        "普通文字",
        "|a|b|",
        "|---|---|",
        "|12|34|",
        "> 引用",
        "> [!note] 说明",
        "[[发布|记录]]",
        "~~~",
        "~~~md",
        "~~~mermaid",
        "$$",
        "$$x|y$$",
        "## 标题",
        "",
    ];
    for seed in 1..=24 {
        let mut rng = Rng::new(seed);
        let mut lines = vec!["前言"];
        lines.extend((0..24).map(|_| pieces[rng.gen_range(pieces.len())]));
        lines.push("结尾");
        let original = lines.join("\n");
        let mut doc = DocumentBuffer::from_markdown(&original);
        for _ in 0..32 {
            let start = 1 + rng.gen_range(lines.len() - 2);
            let offset = lines[..start]
                .iter()
                .map(|line| line.len() + 1)
                .sum::<usize>();
            let a = doc.body_offset_to_doc_pos(offset);
            let b = doc.body_offset_to_doc_pos(offset + lines[start].len());
            let next = pieces[rng.gen_range(pieces.len())];
            doc.replace_selection(DocSelection::new(a, b), next)
                .unwrap();
            lines[start] = next;
            assert_eq!(doc.to_markdown(), lines.join("\n"));
            assert_eq!(doc.source_line_count(), lines.len());
            assert_incremental_matches_full_reparse(&doc);
        }
        while doc.undo().is_some() {
            assert_incremental_matches_full_reparse(&doc);
        }
        assert_eq!(doc.to_markdown(), original);
        while doc.redo().is_some() {
            assert_incremental_matches_full_reparse(&doc);
        }
        assert_eq!(doc.to_markdown(), lines.join("\n"));
    }
}

#[test]
fn block_splice_reports_only_adjacent_edits_and_survives_history() {
    use pigcode_kb::document::BlockSplice;
    let mut doc = DocumentBuffer::from_markdown("---\nowner: test\n---\n# 计划\n甲🌱乙\n尾行");
    let block = doc.blocks()[1].id;
    let before = doc.version();
    doc.replace_block_raw(block, "甲核对乙", None).unwrap();
    let change = BlockSplice {
        index: 1,
        start: "甲".len(),
        removed: "🌱".len(),
        inserted: "核对".len(),
    };
    assert_eq!(doc.single_block_splice_since(before), Some(change));
    assert!(doc.single_block_splice_since(before + 1).is_none());
    doc.undo();
    assert_eq!(
        doc.single_block_splice_since(before + 1),
        Some(BlockSplice {
            removed: change.inserted,
            inserted: change.removed,
            ..change
        })
    );
    assert!(doc.single_block_splice_since(before).is_none());
    doc.redo();
    assert_eq!(doc.single_block_splice_since(before + 2), Some(change));
    let v = doc.version();
    doc.split_block(DocPos::new(block, "甲".len())).unwrap();
    assert!(doc.single_block_splice_since(v).is_none());
    let v = doc.version();
    doc.undo();
    assert!(doc.single_block_splice_since(v).is_none());
    let v = doc.version();
    doc.replace_block_raw(block, "## 改成标题", None).unwrap();
    assert!(doc.single_block_splice_since(v).is_none());
}

#[test]
fn long_paragraph_appends_preserve_offsets_and_fall_back_for_markdown() {
    let lead = format!("---\nteam: offline\n---\n{}", "前一行\n".repeat(129));
    let tail = format!("\n{}# 末章\n", "下一行\n".repeat(266));
    let source = format!("{lead}开始{tail}");
    let mut doc = DocumentBuffer::from_markdown(&source);
    let id = doc.blocks()[129].id;
    let mut raw = "开始".to_owned();
    for addition in [
        "继续",
        "记录 A-2",
        "🚆",
        " ",
        "#",
        "验收/复核",
        " [[地铁",
        "|回归]]",
        " **很长**",
        "  ",
    ] {
        let prev = doc.version();
        let length = raw.len();
        raw.push_str(addition);
        let pos = doc.replace_block_raw(id, &raw, Some(raw.len())).unwrap();
        assert_eq!(pos, DocPos::new(id, raw.len()));
        let edit = doc.single_block_splice_since(prev).unwrap();
        assert_eq!(
            (edit.index, edit.start, edit.removed, edit.inserted),
            (129, length, 0, addition.len())
        );
        assert_eq!(doc.to_markdown(), format!("{lead}{raw}{tail}"));
        assert_incremental_matches_full_reparse(&doc);
        let last = doc.blocks().last().unwrap().id;
        let end = DocPos::new(last, 0);
        assert_eq!(
            doc.doc_pos_to_body_offset(end),
            Some(doc.body_markdown().len())
        );
        assert_eq!(doc.body_offset_to_doc_pos(doc.body_markdown().len()), end);
        assert_eq!(
            doc.source_line(end),
            Some(doc.to_markdown().lines().count() + 1)
        );
    }
    let final_text = doc.to_markdown();
    while doc.can_undo() {
        doc.undo();
    }
    assert_eq!(doc.to_markdown(), source);
    while doc.can_redo() {
        doc.redo();
    }
    assert_eq!(doc.to_markdown(), final_text);
    assert_incremental_matches_full_reparse(&doc);
}

#[test]
fn plain_typing_never_hides_a_new_markdown_boundary_or_a_tag() {
    for (prefix, tail) in [
        ("", "# 标题"),
        ("#", " 标题"),
        ("# 标题", "末尾"),
        ("项目 #", "发布"),
        ("项目 #123", "标签"),
        ("http:/", "/localhost"),
        ("1.", " 任务"),
        ("[显示](", "链接)"),
        ("路径 \\", "*"),
        ("[[目标|说明", "]]"),
        ("~~~\n原文", "\n~~~"),
        ("plain", " *斜体*"),
        ("行首", "\n# 这一节"),
        ("| 表头", " |"),
        ("明细", " #标签"),
        ("开场", " ^anchor"),
        ("ABC", "::"),
    ] {
        let mut doc = DocumentBuffer::from_markdown(prefix);
        let mut raw = prefix.to_owned();
        for ch in tail.chars() {
            raw.push(ch);
            let last = doc.blocks().last().unwrap();
            doc.replace_block_raw(last.id, &format!("{}{ch}", last.raw), None)
                .unwrap();
            assert_eq!(doc.to_markdown(), raw);
            assert_incremental_matches_full_reparse(&doc);
        }
    }
}

#[test]
fn a_full_history_evicts_only_the_oldest_step_after_long_typing() {
    let mut doc = DocumentBuffer::from_markdown("前言");
    let first = doc.blocks()[0].id;
    let mut raw = "前言".to_owned();
    for _ in 0..2150 {
        raw.push('a');
        doc.replace_block_raw(first, &raw, None).unwrap();
    }
    assert_eq!(doc.undo_len(), 2048);
    for _ in 0..2048 {
        assert!(doc.undo().is_some());
    }
    assert!(!doc.can_undo());
    assert_eq!(doc.to_markdown(), format!("前言{}", "a".repeat(102)));
    for _ in 0..2048 {
        assert!(doc.redo().is_some());
    }
    assert_eq!(doc.to_markdown(), raw);
    assert_eq!(doc.undo_len(), 2048);
}
