import 'package:flutter/foundation.dart';

/// Rich showcase Markdown note exercising all 12 Gate 0 grammar categories.
const String kKbPocSampleMarkdown = '''---
id: note-kb-gate0-mobile
type: architecture-note
status: gate0-poc
owner: pigcode-mobile
---

# Pigcode 知识库原生行内实时预览 PoC

欢迎体验纯 Dart 驱动的 **Live Preview** 编辑器，支持 *中英混排*、~~删除线~~、==关键高亮==、`inline_code` 与 Emoji 🚀🎉，以及嵌套 **_粗斜体_** 与转义 \\*字面星号\\*。

参考 [[adr/0002-native-live-preview-editor|原生行内预览决策]]、[[adr/架构决策#存储层|存储设计]] 与 [[research/live-preview-poc-gate#^lp1]]，也可点击外部链接 [Pigcode 设计文档](https://pigcode.dev/docs#architecture) 与标签 #知识库/实时预览 #gate0/mobile。

## 任务清单与交互控件

- [ ] 验证单一 DeltaTextInputClient 跨块回车与退格合块零闪断
- [x] 完成 UTF-8 ↔ UTF-16 中文及 Emoji 代理对映射校验
- 普通列表项：支持嵌套缩进与行内数学公式 \$E = mc^2\$

> [!warning]+ 中文 IME 与跨块选区约束
> 处于中文拼音 Preedit 态时冻结隐藏区间变更，回车与方向键仅用于选词，绝不误拆块或触发 `[[` 补全。

> 普通引用块：左侧绘制稳定石墨竖线，光标离开时自动隐藏 `> ` 前导符号。

## GFM 表格与富媒体块

| 门禁维度 | 移动端目标 | 验证方式 | 备注 \\| 说明 |
| :--- | :---: | :--- | ---: |
| LP-1 中文 IME | 软键盘零闪烁 | Delta 单连接 | `enableDeltaModel` |
| LP-2 语法瞬切 | 激活 < 16 ms | 12 组黄金夹具 | [[adr/0004-kb-storage-and-cross-platform-boundary|ADR-0004]] |
| LP-5 万行压测 | 首帧 < 250 ms | SliverList 虚拟化 | 10,000 行 |

![[assets/kb-architecture-preview.png]]

![[adr/0004-kb-storage-and-cross-platform-boundary#手机端边界|纯 Dart 边界卡片]]

```dart
// 单一文档级 DeltaTextInputClient，避免多 TextField 焦点抖动
final pos = UtfOffsetConverter.utf8ToUtf16('你好🚀世界', 10);
```

\$\$
\\sum_{i=1}^{n} \\text{frame}_i < 16\\text{ms}
\$\$

```mermaid
flowchart LR
  DocumentBuffer --> BlockProjection
  BlockProjection --> SliverViewport
  SliverViewport --> DeltaInputClient
```
''';

/// Verification summary for a generated benchmark document (LP-5).
@immutable
class KbBenchmarkStats {
  const KbBenchmarkStats({
    required this.markdown,
    required this.lineCount,
    required this.utf8Bytes,
    required this.headingCount,
    required this.wikilinkCount,
    required this.tableCount,
    required this.codeFenceCount,
    required this.imageEmbedCount,
  });

  final String markdown;
  final int lineCount;
  final int utf8Bytes;
  final int headingCount;
  final int wikilinkCount;
  final int tableCount;
  final int codeFenceCount;
  final int imageEmbedCount;
}

/// Standardized 10,000-line (~500 KB) mixed CJK/English stress document generator
/// matching `research/live-preview-poc-gate.md` §4 LP-5:
/// - 10,000+ lines (~500 KB)
/// - 200 headings
/// - 500 wikilinks
/// - 40 GFM tables
/// - 80 fenced code blocks
/// - 50 image embeds
abstract final class KbBenchmarkGenerator {
  static KbBenchmarkStats generate10kDocument({
    int targetLines = 10000,
    int headings = 200,
    int wikilinks = 500,
    int tables = 40,
    int codeFences = 80,
    int imageEmbeds = 50,
  }) {
    final buf = StringBuffer();
    buf.writeln('---');
    buf.writeln('id: kb-10k-stress-bench');
    buf.writeln('type: benchmark');
    buf.writeln('target_lines: $targetLines');
    buf.writeln('---');
    buf.writeln();

    var lines = 6;
    var emittedHeadings = 0;
    var emittedWikilinks = 0;
    var emittedTables = 0;
    var emittedCodeFences = 0;
    var emittedImageEmbeds = 0;

    // Distribute 200 sections cleanly across the document.
    for (var s = 0; s < headings; s++) {
      final level = (s % 4) + 1;
      final hashes = '#' * level;
      buf.writeln('$hashes 第 ${s + 1} 节：知识库原生渲染架构与中文排版压测 Section-${s + 1}');
      buf.writeln();
      lines += 2;
      emittedHeadings += 1;

      // 2-3 wikilinks per section -> exact 500 wikilinks across 200 sections.
      final linksInSection = s < (wikilinks - headings * 2) ? 3 : 2;
      final linkParts = <String>[];
      for (var l = 0; l < linksInSection; l++) {
        emittedWikilinks += 1;
        linkParts.add(
          '[[notes/section-${s + 1}-link-$emittedWikilinks|引用节点 #$emittedWikilinks]]',
        );
      }
      buf.writeln(
        '本段包含 **加粗结论**、*斜体说明*、==关键高亮== 与 `offset_map_$s` 校验，关联 ${linkParts.join('、')}，并附带 Emoji 🚀 与标签 #压测/第${(s % 10) + 1}组。',
      );
      buf.writeln();
      lines += 2;

      // Task checkbox items every other section.
      if (s.isEven) {
        final checked = s % 4 == 0 ? 'x' : ' ';
        buf.writeln(
          '- [$checked] 检查第 ${s + 1} 节在 60Hz 滚动下的构帧耗时与 UTF-8 偏移一致性（含中文全角标点与行内公式 \$O(1)\$）',
        );
        lines += 1;
      }

      // 40 GFM tables (every 5th section).
      if (s % 5 == 0 && emittedTables < tables) {
        emittedTables += 1;
        buf.writeln();
        buf.writeln('| 指标编号 | 场景描述 | 目标阈值 | 备注 \\| 校验 |');
        buf.writeln('| :--- | :--- | :---: | ---: |');
        buf.writeln('| T-$emittedTables-1 | 中文 IME 连续输入 | < 16 ms | 零断连 |');
        buf.writeln('| T-$emittedTables-2 | 跨块选区复制还原 | 100% 无损 | UTF-8 |');
        buf.writeln();
        lines += 6;
      }

      // 80 fenced code blocks (2 out of every 5 sections).
      if ((s % 5 == 1 || s % 5 == 3) && emittedCodeFences < codeFences) {
        emittedCodeFences += 1;
        buf.writeln('```dart');
        buf.writeln('// Bench code block #$emittedCodeFences');
        buf.writeln('int benchMetric$emittedCodeFences(int x) => x * 2 + 1;');
        buf.writeln('```');
        buf.writeln();
        lines += 5;
      }

      // 50 image embeds (every 4th section).
      if (s % 4 == 0 && emittedImageEmbeds < imageEmbeds) {
        emittedImageEmbeds += 1;
        buf.writeln('![[assets/bench-figure-$emittedImageEmbeds.png]]');
        buf.writeln();
        lines += 2;
      }

      // Dense prose filler to land near 10,000 lines and ~500 KB.
      for (var p = 0; p < 18; p++) {
        buf.writeln(
          '段落 ${s + 1}.${p + 1}：在虚拟化 SliverList 中仅对视口可见块执行 RichText 排版与 CustomPainter 绘制，确保 10,000 行中英混排笔记仍保持稳定帧率与低内存占用（sample_token_${s}_$p）。',
        );
        buf.writeln();
        lines += 2;
      }
    }

    // Top up cleanly to exact targetLines if short.
    var extra = 0;
    while (lines < targetLines) {
      extra += 1;
      buf.writeln(
        '补充压测行 #$extra：持续检验虚拟化块视口、增量解析与纯 Dart 投影引擎在大文档尾部滚动和编辑时的响应延迟。',
      );
      lines += 1;
      if (lines < targetLines) {
        buf.writeln();
        lines += 1;
      }
    }

    final markdown = buf.toString();
    final utf8Bytes = markdown.codeUnits.fold<int>(0, (acc, cu) {
      if (cu <= 0x7F) {
        return acc + 1;
      }
      if (cu <= 0x7FF) {
        return acc + 2;
      }
      return acc + 3;
    });

    return KbBenchmarkStats(
      markdown: markdown,
      lineCount: lines,
      utf8Bytes: utf8Bytes,
      headingCount: emittedHeadings,
      wikilinkCount: emittedWikilinks,
      tableCount: emittedTables,
      codeFenceCount: emittedCodeFences,
      imageEmbedCount: emittedImageEmbeds,
    );
  }
}
