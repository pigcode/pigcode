import 'dart:convert';
import 'dart:math';

import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/kb_poc/benchmark_generator.dart';
import 'package:pigcode_mobile/features/kb_poc/delta_input_bridge.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/features/kb_poc/markdown_parser.dart';
import 'package:pigcode_mobile/features/kb_poc/projection.dart';
import 'package:pigcode_mobile/features/kb_poc/utf_offset.dart';

void main() {
  group('UtfOffsetConverter (UTF-8 <-> UTF-16 CJK & Emoji)', () {
    test('maps ASCII, 2-byte Latin, 3-byte CJK, and 4-byte Emoji surrogate pairs accurately', () {
      const sample = 'Aé中文🚀🎉ok';
      final utf8Bytes = utf8.encode(sample);
      expect(UtfOffsetConverter.utf8ByteLength(sample), equals(utf8Bytes.length));

      final table = UtfOffsetConverter.buildTable(sample);
      expect(table.utf8Length, equals(utf8Bytes.length));
      expect(table.utf16Length, equals(sample.length));

      // Check every valid character boundary roundtrip.
      // 'A' (1B, 1u) @ u8=0, u16=0
      // 'é' (2B, 1u) @ u8=1, u16=1
      // '中' (3B, 1u) @ u8=3, u16=2
      // '文' (3B, 1u) @ u8=6, u16=3
      // '🚀' (4B, 2u) @ u8=9, u16=4
      // '🎉' (4B, 2u) @ u8=13, u16=6
      // 'o' (1B, 1u) @ u8=17, u16=8
      // 'k' (1B, 1u) @ u8=18, u16=9
      // EOF           @ u8=19, u16=10
      const expectedPairs = <(int, int)>[
        (0, 0),
        (1, 1),
        (3, 2),
        (6, 3),
        (9, 4),
        (13, 6),
        (17, 8),
        (18, 9),
        (19, 10),
      ];
      for (final (u8, u16) in expectedPairs) {
        expect(UtfOffsetConverter.utf8ToUtf16(sample, u8), equals(u16));
        expect(UtfOffsetConverter.utf16ToUtf8(sample, u16), equals(u8));
        expect(table.toUtf16(u8), equals(u16));
        expect(table.toUtf8(u16), equals(u8));
      }

      // Mid-surrogate UTF-16 offset (5 is low surrogate of 🚀) snaps safely to 4.
      expect(UtfOffsetConverter.clampUtf16Boundary(sample, 5), equals(4));
      expect(UtfOffsetConverter.utf16ToUtf8(sample, 5), equals(9));
      expect(table.toUtf8(5), equals(9));

      // Mid-UTF-8 byte offset (11 inside 🚀) snaps safely to UTF-16 start 4.
      expect(UtfOffsetConverter.utf8ToUtf16(sample, 11), equals(4));
      expect(table.toUtf16(11), equals(4));

      // Code-point stepping respects Emoji surrogate pairs.
      expect(UtfOffsetConverter.nextCodePointOffset(sample, 4), equals(6));
      expect(UtfOffsetConverter.prevCodePointOffset(sample, 6), equals(4));
    });

    test('matches live-preview-poc-gate.md §3.1 wikilink + bold example UTF-8 offsets', () {
      const md = '参考 [[adr/架构决策#存储层|存储设计]] 与 **重点结论**。';
      final doc = DocumentBuffer.fromMarkdown(md);
      final block = doc.blockAt(0);
      final caretU16 = UtfOffsetConverter.utf8ToUtf16(block.source, 10);
      final proj = projectBlock(
        block,
        SourceRange(caretU16, caretU16),
        ViewMode.livePreview,
      );
      final table = UtfOffsetConverter.buildTable(block.source);

      // Caret at UTF-8 10 is inside `[[adr/架构决策#存储层|存储设计]]` -> expanded!
      expect(proj.links, hasLength(1));
      expect(proj.links.first.target, equals('adr/架构决策#存储层'));
      // '参考 ' = 7 UTF-8 bytes; '[[adr/架构决策#存储层|存储设计]]' expands into:
      // '[[' (syntax_marker [7,9)), 'adr/架构决策#存储层' (wikilink_raw [9,35)),
      // '|' (syntax_marker [35,36)), '存储设计' (wikilink [36,48)), ']]' (syntax_marker [48,50)).
      expect(
        proj.spans.any(
          (s) =>
              s.style == SpanStyle.wikilinkRaw &&
              table.toUtf8(s.range.start) == 9 &&
              table.toUtf8(s.range.end) == 35,
        ),
        isTrue,
      );
      // Meanwhile `**重点结论**` is untouched -> its `**` markers remain concealed.
      expect(proj.concealed, hasLength(2));
      for (final c in proj.concealed) {
        expect(block.source.substring(c.start, c.end), equals('**'));
      }
      expect(
        proj.spans.any(
          (s) =>
              s.style == SpanStyle.bold &&
              block.source.substring(s.range.start, s.range.end) == '重点结论',
        ),
        isTrue,
      );
    });
  });

  group('DocumentBuffer lossless serialization & unified cross-block Undo/Redo (LP-3)', () {
    test('roundtrips complex Markdown with YAML frontmatter 100% byte-identical', () {
      final doc = DocumentBuffer.fromMarkdown(kKbPocSampleMarkdown);
      expect(doc.frontmatterRaw, isNotNull);
      expect(doc.frontmatterFields['id'], equals('note-kb-gate0-mobile'));
      // Frontmatter must NOT leak into body blocks (first body line after `---`
      // is blank line `""`, followed by `# Pigcode ...`).
      expect(
        doc.blocks.any((b) => b.source.contains('id: note-kb-gate0-mobile')),
        isFalse,
      );
      expect(
        doc.blocks.firstWhere((b) => b.source.isNotEmpty).kind,
        equals(BlockKind.heading),
      );
      expect(doc.toMarkdown(), equals(kKbPocSampleMarkdown));
    });

    test('random cross-block edit sequence + full Undo/Redo is 100% byte-exact', () {
      const initial = '''# 标题一

第一段包含 **加粗** 与 [[目标|别名]] 🚀。

- [ ] 待办 A
- [x] 待办 B

> [!note]+ 提示
> 引用正文

| 列1 | 列2 |
| --- | --- |
| 甲 | 乙 |
''';
      final doc = DocumentBuffer.fromMarkdown(initial);
      final history = <String>[doc.toMarkdown()];
      final rng = Random(42);

      for (var step = 0; step < 30; step++) {
        final action = step % 6;
        final blockIdx = rng.nextInt(doc.blockCount);
        final block = doc.blockAt(blockIdx);

        switch (action) {
          case 0:
            // Insert mixed CJK/Emoji text in a block.
            final off = UtfOffsetConverter.clampUtf16Boundary(
              block.source,
              rng.nextInt(block.source.length + 1),
            );
            doc.replaceBlockText(block.id, off, off, '新🚀');
          case 1:
            // Split block at random offset.
            final off = UtfOffsetConverter.clampUtf16Boundary(
              block.source,
              rng.nextInt(block.source.length + 1),
            );
            doc.splitBlockAt(DocPos(blockId: block.id, utf16Offset: off));
          case 2:
            // Merge block with previous if possible.
            if (doc.blockCount > 1) {
              final target = doc.blockAt(1 + rng.nextInt(doc.blockCount - 1));
              doc.mergeWithPrevious(target.id);
            }
          case 3:
            // Cross-block selection replace across 2-3 blocks.
            if (doc.blockCount >= 3) {
              final a = doc.blockAt(0);
              final b = doc.blockAt(2);
              doc.setSelection(
                DocSelection(
                  anchor: DocPos(
                    blockId: a.id,
                    utf16Offset: UtfOffsetConverter.clampUtf16Boundary(
                      a.source,
                      a.source.length ~/ 2,
                    ),
                  ),
                  focus: DocPos(
                    blockId: b.id,
                    utf16Offset: UtfOffsetConverter.clampUtf16Boundary(
                      b.source,
                      b.source.length ~/ 2,
                    ),
                  ),
                ),
              );
              doc.replaceSelection('跨块替换文本');
            }
          case 4:
            // Toggle a task item if present.
            final taskIdx = doc.blocks.indexWhere((b) => b.isTaskItem);
            if (taskIdx != -1) {
              doc.toggleTaskCheckbox(doc.blockAt(taskIdx).id);
            }
          case 5:
            // Update table cell if present.
            final tableIdx = doc.blocks.indexWhere(
              (b) => b.kind == BlockKind.table,
            );
            if (tableIdx != -1) {
              doc.updateTableCell(doc.blockAt(tableIdx).id, 1, 0, '更新$step');
            }
        }
        history.add(doc.toMarkdown());
      }

      final finalMarkdown = doc.toMarkdown();
      expect(finalMarkdown, isNot(equals(initial)));

      // Undo every single step back to exact initial bytes.
      var undoSteps = 0;
      while (doc.canUndo) {
        expect(doc.undo(), isTrue);
        undoSteps += 1;
      }
      expect(undoSteps, greaterThan(0));
      expect(doc.toMarkdown(), equals(initial));

      // Redo every single step back to exact final bytes.
      var redoSteps = 0;
      while (doc.canRedo) {
        expect(doc.redo(), isTrue);
        redoSteps += 1;
      }
      expect(redoSteps, equals(undoSteps));
      expect(doc.toMarkdown(), equals(finalMarkdown));
    });

    test('selectedMarkdown across 3+ heterogeneous blocks preserves 100% raw Markdown', () {
      const md = '''## 章节标题

正文包含 **加粗** 与 [[笔记|别名]]。

- [ ] 任务项一''';
      final doc = DocumentBuffer.fromMarkdown(md);
      expect(doc.blockCount, equals(5));

      doc.setSelection(
        DocSelection(
          anchor: DocPos(blockId: doc.blockAt(0).id, utf16Offset: 0),
          focus: DocPos(
            blockId: doc.blockAt(4).id,
            utf16Offset: doc.blockAt(4).source.length,
          ),
        ),
      );
      final copied = doc.selectedMarkdown();
      expect(copied, equals('## 章节标题\n\n正文包含 **加粗** 与 [[笔记|别名]]。\n\n- [ ] 任务项一'));
      expect(copied, contains('## '));
      expect(copied, contains('**加粗**'));
      expect(copied, contains('[[笔记|别名]]'));
      expect(copied, contains('- [ ] '));
    });

    test('KbDeltaInputBridge.computeMinimalDiff handles CJK & Emoji surrogate pairs safely', () {
      final diff1 = KbDeltaInputBridge.computeMinimalDiff('你好🚀世界', '你好🚀新世界');
      expect(diff1.start, equals(4));
      expect(diff1.oldEnd, equals(4));
      expect(diff1.inserted, equals('新'));

      final diff2 = KbDeltaInputBridge.computeMinimalDiff('你好🚀世界', '你好🎉世界');
      expect(diff2.start, equals(2));
      expect(diff2.oldEnd, equals(4));
      expect(diff2.inserted, equals('🎉'));
    });
  });

  test('metadata acknowledgement preserves the live body, caret and undo stack', () {
    final doc = DocumentBuffer.fromMarkdown('已输入');
    final id = doc.blockAt(0).id;
    doc.replaceBlockText(id, 3, 3, '新内容');
    final caret = doc.selection.focus;
    const header = '---\nstatus: accepted\n---\n';
    expect(doc.tryUpdateFrontmatter('$header已输入新内容'), isTrue);
    expect(doc.blockAt(0).id, id);
    expect(doc.selection.focus, caret);
    expect(doc.frontmatterFields['status'], 'accepted');
    expect(doc.tryUpdateFrontmatter('$header远端内容'), isFalse);
    expect(doc.undo(), isTrue);
    expect(doc.toMarkdown(), '$header已输入');
  });

  test('paragraph shortcuts match the incremental parser and preserve indented blocks', () {
    for (final source in [
      '', '  ', '中文 🚀 [[链接|文字]] 与 **强调** 和 #标签',
      'https://pigcode.dev/docs', '# 标题', '  - [x] 完成', '2) 有序项',
      '  ***', '   ___', '  ![[资源.png]]', '> [!note] 备注',
      r'$$ x $$', '   ~~~text', '   + 正文', '    普通段落',
    ]) {
      final single = MarkdownBlockParser.parseSingleBlock(source);
      final doc = DocumentBuffer.fromMarkdown(source);
      final parsed = doc.blocks.single;
      expect(doc.toMarkdown(), source);
      expect(parsed.kind, single.kind, reason: source);
      expect(parsed.inlineNodes.map((n) => n.kind), single.inlineNodes.map((n) => n.kind));
    }
    final table = DocumentBuffer.fromMarkdown('姓名 | 备注\n--- | ---\n小张 | 一条说明');
    expect(table.blocks.single.kind, BlockKind.table);
  });

  group('Standardized 10,000-line benchmark generator (LP-5)', () {
    test('meets exact LP-5 document scale and structural quotas', () {
      final stats = KbBenchmarkGenerator.generate10kDocument();
      expect(stats.lineCount, greaterThanOrEqualTo(10000));
      expect(stats.headingCount, equals(200));
      expect(stats.wikilinkCount, equals(500));
      expect(stats.tableCount, equals(40));
      expect(stats.codeFenceCount, equals(80));
      expect(stats.imageEmbedCount, equals(50));
      expect(stats.utf8Bytes, greaterThan(450000));

      final sw = Stopwatch()..start();
      final doc = DocumentBuffer.fromMarkdown(stats.markdown);
      sw.stop();

      expect(doc.toMarkdown(), equals(stats.markdown));
      expect(doc.blockCount, greaterThan(3000));
      // Pure-Dart parse of 10k lines should be well under 250ms budget.
      expect(sw.elapsedMilliseconds, lessThan(250));
    });
  });
}
