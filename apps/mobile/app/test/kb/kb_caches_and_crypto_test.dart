import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:pigcode_mobile/features/kb/kb_frontmatter_editor.dart';
import 'package:pigcode_mobile/state/kb.dart';
import 'package:pigcode_protocol_dart/pigcode_protocol.dart';

void main() {
  group('Pure-Dart SHA-256 (FIPS 180-4 vectors)', () {
    test('matches standard NIST SHA-256 digests', () {
      expect(
        kbSha256Utf8(''),
        equals(
          'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
        ),
      );
      expect(
        kbSha256Utf8('abc'),
        equals(
          'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
        ),
      );
      expect(
        kbSha256Utf8(
          'abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq',
        ),
        equals(
          '248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1',
        ),
      );
    });

    test('hashes multi-block binary payloads deterministically', () {
      final bytes = Uint8List.fromList(List<int>.generate(80000, (i) => i & 0xff));
      final d1 = kbSha256Hex(bytes);
      final d2 = kbSha256Hex(bytes);
      expect(d1, hasLength(64));
      expect(d1, equals(d2));
      bytes[4096] ^= 0x01;
      expect(kbSha256Hex(bytes), isNot(equals(d1)));
    });
  });

  group('Conflict copy relative path builder', () {
    test('preserves folder, stem, and .md extension with formatted timestamp', () {
      final ts = DateTime(2026, 12, 7, 14, 5);
      expect(
        buildKbConflictCopyRelPath('engineering/架构决策.md', ts),
        equals('engineering/架构决策 (冲突 2026-12-07 14-05).md'),
      );
      expect(
        buildKbConflictCopyRelPath('README.md', ts),
        equals('README (冲突 2026-12-07 14-05).md'),
      );
      expect(
        buildKbConflictCopyRelPath('engineering/架构决策.md', ts, duplicateIndex: 2),
        equals('engineering/架构决策 (冲突 2026-12-07 14-05)-2.md'),
      );
      expect(
        buildKbConflictCopyRelPath('notes/plain', ts),
        equals('notes/plain (冲突 2026-12-07 14-05).md'),
      );
    });
  });

  group('KbAssetLruCache', () {
    test('enforces byte cap, promotes MRU reads, and evicts LRU blobs', () async {
      final store = InMemoryKbLocalStore();
      var now = DateTime.utc(2026, 12, 7, 12, 0);
      DateTime nextTick() {
        now = now.add(const Duration(seconds: 1));
        return now;
      }

      // 100 KiB cap for deterministic LRU eviction testing.
      final cache = KbAssetLruCache(
        store: store,
        maxBytes: 100 * 1024,
        clock: nextTick,
      );

      final blobA = Uint8List(40 * 1024)..fillRange(0, 40 * 1024, 1);
      final blobB = Uint8List(40 * 1024)..fillRange(0, 40 * 1024, 2);
      final blobC = Uint8List(40 * 1024)..fillRange(0, 40 * 1024, 3);
      final shaA = kbSha256Hex(blobA);
      final shaB = kbSha256Hex(blobB);
      final shaC = kbSha256Hex(blobC);

      expect(
        await cache.put(
          kbId: 'kb_1',
          relPath: 'assets/a.png',
          sha256: shaA,
          mimeType: 'image/png',
          bytes: blobA,
        ),
        isTrue,
      );
      expect(
        await cache.put(
          kbId: 'kb_1',
          relPath: 'assets/b.png',
          sha256: shaB,
          mimeType: 'image/png',
          bytes: blobB,
        ),
        isTrue,
      );
      expect(cache.totalBytes, equals(80 * 1024));
      expect(cache.lruOrderSha256, equals(<String>[shaA, shaB]));

      // Access A -> promotes A to MRU so B becomes the eviction candidate.
      final loadedA = await cache.getByPath('kb_1', 'assets/a.png');
      expect(loadedA, equals(blobA));
      expect(cache.lruOrderSha256, equals(<String>[shaB, shaA]));

      // Insert C (40 KiB): 80 + 40 = 120 > 100 KiB -> B MUST be evicted, A & C remain!
      expect(
        await cache.put(
          kbId: 'kb_1',
          relPath: 'assets/c.png',
          sha256: shaC,
          mimeType: 'image/png',
          bytes: blobC,
        ),
        isTrue,
      );
      expect(cache.totalBytes, equals(80 * 1024));
      expect(cache.lruOrderSha256, equals(<String>[shaA, shaC]));
      expect(cache.cachedShaForPath('kb_1', 'assets/b.png'), isNull);
      expect(await cache.getBySha256(shaB), isNull);
      expect(cache.cachedShaForPath('kb_1', 'assets/a.png'), equals(shaA));
      expect(cache.cachedShaForPath('kb_1', 'assets/c.png'), equals(shaC));

      // Single payload exceeding maxBytes is safely skipped without breaking cap.
      final huge = Uint8List(120 * 1024);
      expect(
        await cache.put(
          kbId: 'kb_1',
          relPath: 'assets/huge.bin',
          sha256: kbSha256Hex(huge),
          mimeType: 'application/octet-stream',
          bytes: huge,
        ),
        isFalse,
      );
      expect(cache.totalBytes, equals(80 * 1024));

      // Re-hydrate a fresh instance from the same store and verify persistence.
      final rehydrated = KbAssetLruCache(
        store: store,
        maxBytes: 100 * 1024,
        clock: nextTick,
      );
      await rehydrated.hydrate();
      expect(rehydrated.entryCount, equals(2));
      expect(await rehydrated.getByPath('kb_1', 'assets/c.png'), equals(blobC));
    });

    test('FileSystemKbLocalStore round-trips JSON and binary blobs cleanly', () async {
      final tmp = await Directory.systemTemp.createTemp('pigcode_kb_fs_test_');
      addTearDown(() async {
        if (await tmp.exists()) {
          await tmp.delete(recursive: true);
        }
      });

      final fsStore = FileSystemKbLocalStore(baseDirectory: tmp);
      await fsStore.writeJsonString('idx', '{"ok":true}');
      expect(await fsStore.readJsonString('idx'), equals('{"ok":true}'));

      final bytes = Uint8List.fromList(<int>[1, 2, 3, 4, 5, 6, 7, 8]);
      await fsStore.writeBinary('assets', 'abc123.bin', bytes);
      expect(await fsStore.readBinary('assets', 'abc123.bin'), equals(bytes));

      await fsStore.deleteBinary('assets', 'abc123.bin');
      expect(await fsStore.readBinary('assets', 'abc123.bin'), isNull);
    });
  });

  group('KbOfflineCache & Outline Helpers', () {
    test('bounds recent notes LRU, redacts rootPath, and persists drafts', () async {
      final store = InMemoryKbLocalStore();
      final offline = KbOfflineCache(store: store, maxRecentNotes: 2);

      KbNoteDetail makeDetail(String relPath, int rev) => KbNoteDetail(
        body: 'body $relPath',
        contentSha256: kbSha256Utf8('body $relPath'),
        properties: const <String, Object?>{},
        rawContent: '# $relPath\n\nbody $relPath',
        summary: KbNoteSummary(
          backlinkCount: 0,
          byteSize: 20,
          createdAt: '2026-12-07T10:00:00Z',
          folder: '',
          hasFrontmatter: false,
          noteKey: 'path:$relPath',
          outlinkCount: 0,
          relPath: relPath,
          revision: rev,
          title: relPath,
          updatedAt: '2026-12-07T10:00:00Z',
          wordCount: 3,
        ),
      );

      await offline.cacheNote('kb_1', makeDetail('a.md', 1));
      await offline.cacheNote('kb_1', makeDetail('b.md', 1));
      await offline.cacheNote('kb_1', makeDetail('c.md', 1));
      expect(offline.cachedNoteCount, equals(2));
      expect(offline.readCachedNote('kb_1', 'a.md'), isNull);
      expect(offline.readCachedNote('kb_1', 'b.md'), isNotNull);
      expect(offline.readCachedNote('kb_1', 'c.md'), isNotNull);

      await offline.cacheKbsForHost('host_1', <KbSummary>[
        const KbSummary(
          createdAt: '2026-12-07T10:00:00Z',
          defaultAgentPolicy: KbAgentPolicy.approvalWrite,
          description: 'test',
          globalEnabled: true,
          hasMetaLayer: true,
          hostId: 'host_1',
          id: 'kb_1',
          name: '工程库',
          noteCount: 3,
          rootPath: '/Users/secret/should-be-redacted',
          trashRetentionDays: 30,
          updatedAt: '2026-12-07T10:00:00Z',
        ),
      ]);
      final cachedKbs = offline.readCachedKbsForHost('host_1');
      expect(cachedKbs.single.rootPath, isNull);

      await offline.enqueueDraft(
        const KbPendingDraft(
          kbId: 'kb_1',
          relPath: 'b.md',
          baseRevision: 1,
          rawContent: '# updated offline',
          queuedAtIso: '2026-12-07T12:00:00Z',
        ),
      );
      final restarted = KbOfflineCache(store: store, maxRecentNotes: 2);
      await restarted.hydrate();
      expect(restarted.getDraft('kb_1', 'b.md')?.rawContent, equals('# updated offline'));
    });

    test('extracts outline skipping frontmatter & code fences and reorders sections', () {
      const md = '''---
title: 架构文档
---
# 第一章
内容 A

```md
# 代码块内假标题
```

# 第二章
内容 B

# 第三章
内容 C''';

      final outline = extractKbOutline(md);
      expect(outline.map((h) => h.title).toList(), equals(<String>['第一章', '第二章', '第三章']));

      final reordered = reorderKbOutlineSection(md, 2, 0);
      final outlineAfter = extractKbOutline(reordered);
      expect(
        outlineAfter.map((h) => h.title).toList(),
        equals(<String>['第三章', '第一章', '第二章']),
      );
      expect(reordered, contains('内容 C'));
      expect(reordered, contains('内容 A'));
      expect(reordered, contains('内容 B'));
    });

    test('resolveKbDiagnosticQuickFix resolves schema-valid values and never writes host prose', () {
      const selectWithDefault = KbFieldDef(
        key: 'status',
        kind: KbFieldKind.select,
        label: '状态',
        defaultValue: 'accepted',
        options: <KbSelectOption>[
          KbSelectOption(label: '提议中', value: 'proposed'),
          KbSelectOption(label: '已采纳', value: 'accepted'),
          KbSelectOption(label: '已废弃', value: 'deprecated'),
        ],
      );
      const selectNoDefault = KbFieldDef(
        key: 'priority',
        kind: KbFieldKind.select,
        label: '优先级',
        options: <KbSelectOption>[
          KbSelectOption(label: 'P0', value: 'p0'),
          KbSelectOption(label: 'P1', value: 'p1'),
        ],
      );
      const multiSelectField = KbFieldDef(
        key: 'areas',
        kind: KbFieldKind.multiSelect,
        label: '领域',
        options: <KbSelectOption>[
          KbSelectOption(label: '桌面', value: 'desktop'),
          KbSelectOption(label: '移动', value: 'mobile'),
        ],
      );
      const boolField = KbFieldDef(
        key: 'pinned',
        kind: KbFieldKind.boolean,
        label: '置顶',
      );
      const numberField = KbFieldDef(
        key: 'estimate',
        kind: KbFieldKind.number,
        label: '工时',
      );
      const datetimeField = KbFieldDef(
        key: 'reviewed_at',
        kind: KbFieldKind.datetime,
        label: '评审时间',
      );
      const urlField = KbFieldDef(
        key: 'spec_url',
        kind: KbFieldKind.url,
        label: '文档链接',
      );
      const relationField = KbFieldDef(
        key: 'related',
        kind: KbFieldKind.relation,
        label: '关联文档',
        multiple: true,
      );

      // 1. Select with real pigcode-kb host prose -> uses valid defaultValue, never prose.
      final statusFix = resolveKbDiagnosticQuickFix(
        diagnostic: const KbPropertyDiagnostic(
          fieldKey: 'status',
          kind: KbDiagnosticKind.unknownOption,
          message: "Field 'status' has unknown option 'bogus'",
          rawValue: 'bogus',
          suggestedFix: 'Choose one of: proposed, accepted, deprecated',
        ),
        field: selectWithDefault,
        currentValue: 'bogus',
      );
      expect(statusFix?.value, equals('accepted'));

      // 2. Select without defaultValue -> picks first valid schema option.
      final priorityFix = resolveKbDiagnosticQuickFix(
        diagnostic: const KbPropertyDiagnostic(
          fieldKey: 'priority',
          kind: KbDiagnosticKind.unknownOption,
          message: "Field 'priority' has unknown option 'p9'",
          suggestedFix: 'Choose one of: p0, p1',
        ),
        field: selectNoDefault,
        currentValue: 'p9',
      );
      expect(priorityFix?.value, equals('p0'));

      // 3. MultiSelect scalar string wraps into valid list; unknown entries filtered.
      final multiWrapFix = resolveKbDiagnosticQuickFix(
        diagnostic: const KbPropertyDiagnostic(
          fieldKey: 'areas',
          kind: KbDiagnosticKind.typeMismatch,
          message: "Field 'areas' expects a list of options",
          suggestedFix: "Wrap 'areas' value in a YAML list",
        ),
        field: multiSelectField,
        currentValue: 'mobile',
      );
      expect(multiWrapFix?.value, equals(<String>['mobile']));

      final multiUnknownFix = resolveKbDiagnosticQuickFix(
        diagnostic: const KbPropertyDiagnostic(
          fieldKey: 'areas',
          kind: KbDiagnosticKind.unknownOption,
          message: "Field 'areas' contains unknown option 'web'",
          suggestedFix: 'Valid options: desktop, mobile',
        ),
        field: multiSelectField,
        currentValue: <Object?>['desktop', 'web'],
      );
      expect(multiUnknownFix?.value, equals(<String>['desktop']));

      // 4. Boolean and number coerce valid string representations.
      final boolFix = resolveKbDiagnosticQuickFix(
        diagnostic: const KbPropertyDiagnostic(
          fieldKey: 'pinned',
          kind: KbDiagnosticKind.typeMismatch,
          message: "Field 'pinned' expects a boolean",
          suggestedFix: 'Use true or false',
        ),
        field: boolField,
        currentValue: 'true',
      );
      expect(boolFix?.value, isTrue);

      final numFix = resolveKbDiagnosticQuickFix(
        diagnostic: const KbPropertyDiagnostic(
          fieldKey: 'estimate',
          kind: KbDiagnosticKind.typeMismatch,
          message: "Field 'estimate' expects a number",
          suggestedFix: "Convert 'estimate' to numeric value 4.5",
        ),
        field: numberField,
        currentValue: '4.5',
      );
      expect(numFix?.value, equals(4.5));

      // 5. Datetime / URL / BrokenRelation prose hints MUST return null (hint-only + manual edit).
      expect(
        resolveKbDiagnosticQuickFix(
          diagnostic: const KbPropertyDiagnostic(
            fieldKey: 'reviewed_at',
            kind: KbDiagnosticKind.typeMismatch,
            message: "Field 'reviewed_at' expects ISO-8601/RFC3339 datetime string",
            suggestedFix: 'Format as ISO-8601 UTC (e.g. 2026-12-07T10:00:00Z)',
          ),
          field: datetimeField,
          currentValue: 'yesterday',
        ),
        isNull,
      );
      expect(
        resolveKbDiagnosticQuickFix(
          diagnostic: const KbPropertyDiagnostic(
            fieldKey: 'spec_url',
            kind: KbDiagnosticKind.typeMismatch,
            message: "Field 'spec_url' expects a valid URL",
            suggestedFix: 'Provide a URL with scheme (e.g. https://...)',
          ),
          field: urlField,
          currentValue: 'not-a-url',
        ),
        isNull,
      );
      expect(
        resolveKbDiagnosticQuickFix(
          diagnostic: const KbPropertyDiagnostic(
            fieldKey: 'related',
            kind: KbDiagnosticKind.brokenRelation,
            message: "Relation field 'related' references missing target 'ghost'",
            suggestedFix: 'Remove stale reference or create target note',
          ),
          field: relationField,
          currentValue: <String>['ghost'],
        ),
        isNull,
      );
    });

    test('canonical Obsidian filename stem and user property count exclude internal keys', () {
      expect(
        kbFilenameStem('adr/ADR-0001 知识库架构总览.md'),
        equals('ADR-0001 知识库架构总览'),
      );
      expect(kbFilenameStem('未命名.MD'), equals('未命名'));
      expect(kbParentFolder('adr/ADR-0001 知识库架构总览.md'), equals('adr'));
      expect(kbParentFolder('未命名.md'), equals(''));

      expect(
        kbUserPropertyCount(const <String, Object?>{
          'id': 'nt_01H',
          'created_at': '2026-12-07T10:00:00Z',
          'updated_at': '2026-12-07T10:00:00Z',
          'source': 'manual',
          'title': 'legacy title',
          'type': 'adr',
        }),
        equals(0),
      );
      expect(
        kbUserPropertyCount(const <String, Object?>{
          'id': 'nt_01H',
          'title': 'legacy title',
          'status': 'accepted',
          'owner': 'alice',
        }),
        equals(2),
      );
    });
  });
}
