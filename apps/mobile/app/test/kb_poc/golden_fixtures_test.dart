import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/kb_poc/document_model.dart';
import 'package:pigcode_mobile/features/kb_poc/projection.dart';
import 'package:pigcode_mobile/features/kb_poc/utf_offset.dart';

const List<String> _requiredFixtures = <String>[
  'cjk_mixed_inline.json',
  'caret_enter_leave_inline.json',
  'nested_and_unclosed_marks.json',
  'wikilink_variants.json',
  'headings_and_outline.json',
  'nested_lists_and_tasks.json',
  'blockquote_and_callout.json',
  'fenced_code_and_lang.json',
  'gfm_table_cjk.json',
  'math_inline_and_block.json',
  'mermaid_block.json',
  'frontmatter_and_tags.json',
];

Directory _resolveFixturesDir() {
  final candidates = <String>[
    '../../../fixtures/kb_live_preview',
    '../../fixtures/kb_live_preview',
    'fixtures/kb_live_preview',
    'pigcode/fixtures/kb_live_preview',
  ];
  for (final rel in candidates) {
    final dir = Directory(rel);
    if (dir.existsSync()) {
      return dir;
    }
  }
  throw StateError(
    'Could not locate pigcode/fixtures/kb_live_preview from ${Directory.current.path}',
  );
}

Map<String, Object?> _serializeBlockProjectionToUtf8Json(
  BlockNode block,
  BlockProjection proj,
) {
  final table = UtfOffsetConverter.buildTable(block.source);

  List<int> toUtf8Pair(SourceRange r) => <int>[
    table.toUtf8(r.start),
    table.toUtf8(r.end),
  ];

  return <String, Object?>{
    'kind': block.kind.wireName,
    'raw': block.source,
    'widget_kind': proj.widgetKind.wireName,
    'active': proj.active,
    'concealed': proj.concealed.map(toUtf8Pair).toList(),
    'replacements': proj.replacements
        .map(
          (r) => <String, Object?>{
            'range': toUtf8Pair(r.range),
            'display': r.displayText,
            'kind': r.kind.wireName,
          },
        )
        .toList(),
    'spans': proj.spans
        .map(
          (s) => <String, Object?>{
            'range': toUtf8Pair(s.range),
            'style': s.style.wireName,
          },
        )
        .toList(),
    'strikes': proj.strikes.map(toUtf8Pair).toList(),
    'line_fills': proj.lineFills.map((f) {
      final map = <String, Object?>{
        'range': toUtf8Pair(f.range),
        'kind': f.kind.wireName,
      };
      if (f.kind == LineFillKind.quoteBar && f.depth != null) {
        map['depth'] = f.depth;
      }
      if (f.kind == LineFillKind.calloutBar && f.calloutType != null) {
        map['callout_type'] = f.calloutType;
      }
      return map;
    }).toList(),
    'links': proj.links
        .map(
          (l) => <String, Object?>{
            'range': toUtf8Pair(l.range),
            'target': l.target,
            'kind': l.kind.wireName,
          },
        )
        .toList(),
  };
}

void main() {
  final fixturesDir = _resolveFixturesDir();

  group('Shared Cross-Language Golden Fixtures (pigcode/fixtures/kb_live_preview/)', () {
    test('all 12 canonical fixture files exist on disk', () {
      for (final fileName in _requiredFixtures) {
        final file = File('${fixturesDir.path}/$fileName');
        expect(file.existsSync(), isTrue, reason: 'Missing fixture: $fileName');
      }
    });

    for (final fileName in _requiredFixtures) {
      test('100% parity with $fileName', () {
        final file = File('${fixturesDir.path}/$fileName');
        final rawJson =
            jsonDecode(file.readAsStringSync()) as Map<String, Object?>;
        expect(rawJson['schema_version'], equals(1));

        final markdown = rawJson['markdown']! as String;
        final doc = DocumentBuffer.fromMarkdown(markdown);

        // 1. Lossless roundtrip check.
        expect(
          doc.toMarkdown(),
          equals(markdown),
          reason: 'Lossless toMarkdown() drift in $fileName',
        );

        // 2. Frontmatter isolation check.
        final expectedFm =
            rawJson['expected_frontmatter'] as Map<String, Object?>?;
        if (expectedFm == null) {
          expect(doc.frontmatter, isNull, reason: 'Unexpected frontmatter in $fileName');
        } else {
          expect(doc.frontmatter, isNotNull, reason: 'Missing frontmatter in $fileName');
          expect(doc.frontmatter!.raw, equals(expectedFm['raw']));
          expect(doc.frontmatter!.yaml, equals(expectedFm['yaml']));
          expect(doc.frontmatter!.lineCount, equals(expectedFm['line_count']));
        }

        // 3. Verify EVERY case and EVERY block with UTF-8 <-> UTF-16 offset conversion.
        final cases = (rawJson['cases']! as List<Object?>)
            .cast<Map<String, Object?>>();
        expect(cases, isNotEmpty);

        for (final testCase in cases) {
          final caseId = testCase['id']! as String;
          final mode = ViewMode.fromWireName(testCase['mode']! as String);
          final selJson = testCase['selection'] as Map<String, Object?>?;
          DocSelection? docSel;

          if (selJson != null) {
            final anchorJson = selJson['anchor']! as Map<String, Object?>;
            final focusJson = selJson['focus']! as Map<String, Object?>;
            final anchorBlockIdx = anchorJson['block']! as int;
            final anchorUtf8 = anchorJson['utf8']! as int;
            final focusBlockIdx = focusJson['block']! as int;
            final focusUtf8 = focusJson['utf8']! as int;

            final anchorBlock = doc.blockAt(anchorBlockIdx);
            final focusBlock = doc.blockAt(focusBlockIdx);

            docSel = DocSelection(
              anchor: DocPos(
                blockId: anchorBlock.id,
                utf16Offset: UtfOffsetConverter.utf8ToUtf16(
                  anchorBlock.source,
                  anchorUtf8,
                ),
              ),
              focus: DocPos(
                blockId: focusBlock.id,
                utf16Offset: UtfOffsetConverter.utf8ToUtf16(
                  focusBlock.source,
                  focusUtf8,
                ),
              ),
            );
          }

          final expectedBlocks = (testCase['expected_blocks']! as List<Object?>)
              .cast<Map<String, Object?>>();
          expect(
            doc.blockCount,
            equals(expectedBlocks.length),
            reason: 'Block count mismatch in $fileName / $caseId',
          );

          for (var i = 0; i < expectedBlocks.length; i++) {
            final block = doc.blockAt(i);
            final activeRangeUtf16 = docSel != null
                ? doc.selectionRangeInBlock(block.id, docSel)
                : null;
            final projection = projectBlock(block, activeRangeUtf16, mode);
            final actual = _serializeBlockProjectionToUtf8Json(
              block,
              projection,
            );
            expect(
              actual,
              equals(expectedBlocks[i]),
              reason: 'Projection mismatch in $fileName / $caseId / block[$i]',
            );
          }
        }
      });
    }
  });
}
