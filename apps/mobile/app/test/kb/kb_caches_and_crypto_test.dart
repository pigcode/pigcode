import 'dart:async';
import 'dart:convert';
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
    test(
      'same library and path on two hosts stay separate across restart',
      () async {
        final store = InMemoryKbLocalStore();
        final cache = KbOfflineCache(store: store);
        final assets = KbAssetLruCache(store: store);
        for (final owner in ['A', 'B']) {
          final view = cache.forHost(owner);
          await view.cacheTreeForKb('same', [
            KbTreeNode(
              kind: KbTreeNodeKind.note,
              name: owner,
              relPath: 'one.md',
            ),
          ]);
          await view.enqueueDraft(
            KbPendingDraft(
              hostId: owner,
              kbId: 'same',
              relPath: 'one.md',
              baseRevision: 1,
              rawContent: owner,
              queuedAtIso: '2026-12-15',
            ),
          );
          final bytes = Uint8List.fromList(owner.codeUnits);
          await assets.put(
            hostId: owner,
            kbId: 'same',
            relPath: 'image.png',
            sha256: kbSha256Hex(bytes),
            mimeType: 'image/png',
            bytes: bytes,
          );
        }
        final fresh = KbOfflineCache(store: store);
        final freshAssets = KbAssetLruCache(store: store);
        await fresh.hydrate();
        for (final owner in ['A', 'B']) {
          final view = fresh.forHost(owner);
          expect(view.pendingDrafts.length, 1);
          expect(view.getDraft('same', 'one.md')?.rawContent, owner);
          expect(view.readCachedTreeForKb('same').single.name, owner);
          expect(
            await freshAssets.getByPath('same', 'image.png', hostId: owner),
            owner.codeUnits,
          );
        }
        await fresh.forHost('B').removeDraft('same', 'one.md');
        expect(fresh.forHost('A').pendingDrafts.length, 1);
        expect(fresh.forHost('B').pendingDrafts, isEmpty);
      },
    );

    test(
      'one malformed record cannot erase the other pending drafts',
      () async {
        final store = InMemoryKbLocalStore();
        const first = KbPendingDraft(
          kbId: 'a',
          relPath: '原稿.md',
          baseRevision: 2,
          rawContent: '早先的内容',
          queuedAtIso: '2026-12-15',
        );
        final broken = {
          ...first.toJson(),
          'relPath': '另一篇.md',
          'baseRevision': 'oops',
        };
        await store.writeJsonString(
          kbPendingDraftsStorageKey,
          jsonEncode([first.toJson(), broken]),
        );
        final cache = KbOfflineCache(store: store);
        await cache.hydrate();
        expect(cache.getDraft('a', '原稿.md')?.rawContent, '早先的内容');
        await cache.enqueueDraft(
          KbPendingDraft.fromJson({...first.toJson(), 'relPath': '新笔记.md'}),
        );
        final data =
            jsonDecode((await store.readJsonString(kbPendingDraftsStorageKey))!)
                as List;
        expect(data, contains(equals(broken)));
        expect(data, hasLength(3));
      },
    );

    test(
      'an unreadable queue is not overwritten, retry after repair works',
      () async {
        final store = InMemoryKbLocalStore();
        const raw = '[{"kbId":"a","rawContent":"原始文字"';
        await store.writeJsonString(kbPendingDraftsStorageKey, raw);
        final cache = KbOfflineCache(store: store);
        await cache.hydrate();
        const pending = KbPendingDraft(
          kbId: 'a',
          relPath: '笔记.md',
          baseRevision: 2,
          rawContent: '新的内容',
          queuedAtIso: '2026-12-15',
        );
        await expectLater(
          cache.enqueueDraft(pending),
          throwsA(isA<FormatException>()),
        );
        expect(await store.readJsonString(kbPendingDraftsStorageKey), raw);
        await store.writeJsonString(kbPendingDraftsStorageKey, '[]');
        await cache.enqueueDraft(pending);
        expect(cache.getDraft('a', '笔记.md'), pending);
      },
    );

    test('draft writes are serialized across tabs and a stale ack cannot remove new text', () async {
      final root = await Directory.systemTemp.createTemp('pigcode-kb-drafts-');
      addTearDown(() => root.delete(recursive: true));
      final store = FileSystemKbLocalStore(baseDirectory: root);
      final cache = KbOfflineCache(store: store);
      const original = KbPendingDraft(
        kbId: 'a',
        relPath: 'a.md',
        rawContent: '第一版',
        baseRevision: 1,
        queuedAtIso: '2026-12-14T12:00:00Z',
      );
      final edited = original.copyWith(rawContent: '第二版');
      await Future.wait([
        cache.enqueueDraft(original),
        cache.enqueueDraft(edited),
        cache.enqueueDraft(KbPendingDraft.fromJson({...original.toJson(), 'relPath': 'b.md'})),
      ]);
      await cache.removeDraft('a', 'a.md', expected: original);
      final reopened = KbOfflineCache(store: store);
      await reopened.hydrate();
      expect(reopened.getDraft('a', 'a.md')!.rawContent, '第二版');
      expect(reopened.getDraft('a', 'b.md')!.rawContent, '第一版');
    });

    test('a failed disk write is not reported as a queued draft and can be retried', () async {
      final root = await Directory.systemTemp.createTemp('pigcode-kb-drafts-');
      addTearDown(() => root.delete(recursive: true));
      final blocker = File('${root.path}/meta');
      await blocker.writeAsString('占用目录位置');
      final cache = KbOfflineCache(
        store: FileSystemKbLocalStore(baseDirectory: root),
      );
      const draft = KbPendingDraft(
        kbId: 'a',
        relPath: 'a.md',
        rawContent: '未保存',
        baseRevision: 1,
        queuedAtIso: '2026-12-14T12:00:00Z',
      );
      await expectLater(cache.enqueueDraft(draft), throwsA(isA<FileSystemException>()));
      expect(cache.pendingDrafts, isEmpty);
      await blocker.delete();
      await cache.enqueueDraft(draft);
      expect(cache.getDraft('a', 'a.md'), same(draft));
    });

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

    test(
      'KbOfflineCache and KbAssetLruCache share a single hydration Future without clobbering disk data under concurrency',
      () async {
        final backing = InMemoryKbLocalStore();

        KbNoteDetail makeDetail(String relPath, String text) => KbNoteDetail(
          body: text,
          contentSha256: kbSha256Utf8(text),
          properties: const <String, Object?>{},
          rawContent: text,
          summary: KbNoteSummary(
            backlinkCount: 0,
            byteSize: text.length,
            createdAt: '2026-12-08T10:00:00Z',
            folder: '',
            hasFrontmatter: false,
            noteKey: 'path:$relPath',
            outlinkCount: 0,
            relPath: relPath,
            revision: 1,
            title: relPath,
            updatedAt: '2026-12-08T10:00:00Z',
            wordCount: 2,
          ),
        );

        // Pre-seed disk store before simulating a cold start with concurrent calls.
        final seedOffline = KbOfflineCache(store: backing);
        await seedOffline.cacheNote('kb_1', makeDetail('disk_note.md', 'from disk'));
        await seedOffline.enqueueDraft(
          const KbPendingDraft(
            hostId: 'host_alpha',
            kbId: 'kb_1',
            relPath: 'disk_draft.md',
            baseRevision: 1,
            rawContent: 'draft from disk',
            queuedAtIso: '2026-12-08T10:00:00Z',
          ),
        );

        final diskAssetBytes = Uint8List.fromList(<int>[10, 20, 30, 40]);
        final diskAssetSha = kbSha256Hex(diskAssetBytes);
        final seedAssets = KbAssetLruCache(store: backing, maxBytes: 1024 * 1024);
        await seedAssets.put(
          kbId: 'kb_1',
          relPath: 'assets/disk.png',
          sha256: diskAssetSha,
          mimeType: 'image/png',
          bytes: diskAssetBytes,
        );

        // Gate store reads behind a Completer so concurrent calls overlap mid-hydration.
        final gate = Completer<void>();
        final gatedStore = _GatedKbLocalStore(inner: backing, readGate: gate);

        final coldOffline = KbOfflineCache(store: gatedStore);
        final f1 = coldOffline.cacheNote('kb_1', makeDetail('new_note.md', 'concurrent write'));
        final f2 = coldOffline.enqueueDraft(
          const KbPendingDraft(
            hostId: 'host_alpha',
            kbId: 'kb_1',
            relPath: 'new_draft.md',
            baseRevision: 2,
            rawContent: 'concurrent draft',
            queuedAtIso: '2026-12-08T10:05:00Z',
          ),
        );

        final coldAssets = KbAssetLruCache(store: gatedStore, maxBytes: 1024 * 1024);
        final newAssetBytes = Uint8List.fromList(<int>[50, 60, 70, 80]);
        final newAssetSha = kbSha256Hex(newAssetBytes);
        final f3 = coldAssets.put(
          kbId: 'kb_1',
          relPath: 'assets/new.png',
          sha256: newAssetSha,
          mimeType: 'image/png',
          bytes: newAssetBytes,
        );
        final f4 = coldAssets.getBySha256(diskAssetSha);

        // Release disk reads and await all concurrent callers.
        gate.complete();
        await Future.wait<Object?>(<Future<Object?>>[f1, f2, f3, f4]);

        // Only 1 read per persisted key happened (shared _hydrateFuture).
        expect(gatedStore.readCounts['kb_offline_cache_v1'], equals(1));
        expect(gatedStore.readCounts['kb_pending_drafts_v1'], equals(1));
        expect(gatedStore.readCounts['kb_asset_lru_index_v1'], equals(1));

        // Pre-existing disk records AND concurrent new writes both survived intact!
        expect(coldOffline.readCachedNote('kb_1', 'disk_note.md'), isNotNull);
        expect(coldOffline.readCachedNote('kb_1', 'new_note.md'), isNotNull);
        expect(coldOffline.forHost('host_alpha').getDraft('kb_1', 'disk_draft.md')?.hostId, equals('host_alpha'));
        expect(coldOffline.forHost('host_alpha').getDraft('kb_1', 'new_draft.md')?.hostId, equals('host_alpha'));
        expect(await f4, equals(diskAssetBytes));
        expect(await coldAssets.getBySha256(newAssetSha), equals(newAssetBytes));
      },
    );

    test(
      'KbPendingDraft round-trips hostId and remains backward-compatible with legacy JSON lacking hostId',
      () {
        const scoped = KbPendingDraft(
          hostId: 'host_123',
          kbId: 'kb_arch',
          relPath: 'notes/a.md',
          baseRevision: 4,
          rawContent: '# A',
          properties: <String, Object?>{'status': 'accepted'},
          noteType: 'adr',
          queuedAtIso: '2026-12-08T11:00:00Z',
        );
        final roundTrip = KbPendingDraft.fromJson(scoped.toJson());
        expect(roundTrip.hostId, equals('host_123'));
        expect(roundTrip.properties, equals(<String, Object?>{'status': 'accepted'}));
        expect(roundTrip.noteType, equals('adr'));

        final legacy = KbPendingDraft.fromJson(const <String, Object?>{
          'kbId': 'kb_arch',
          'relPath': 'notes/legacy.md',
          'baseRevision': 2,
          'rawContent': '# Legacy',
          'queuedAtIso': '2026-12-07T11:00:00Z',
        });
        expect(legacy.hostId, isNull);
        expect(legacy.kbId, equals('kb_arch'));
        expect(legacy.relPath, equals('notes/legacy.md'));
      },
    );
  });
}

final class _GatedKbLocalStore implements KbLocalStore {
  _GatedKbLocalStore({required this.inner, required this.readGate});

  final KbLocalStore inner;
  final Completer<void> readGate;
  final Map<String, int> readCounts = <String, int>{};

  @override
  Future<String?> readJsonString(String key) async {
    readCounts[key] = (readCounts[key] ?? 0) + 1;
    await readGate.future;
    return inner.readJsonString(key);
  }

  @override
  Future<void> writeJsonString(String key, String value) =>
      inner.writeJsonString(key, value);

  @override
  Future<void> deleteKey(String key) => inner.deleteKey(key);

  @override
  Future<Uint8List?> readBinary(String bucket, String name) =>
      inner.readBinary(bucket, name);

  @override
  Future<void> writeBinary(String bucket, String name, Uint8List bytes) =>
      inner.writeBinary(bucket, name, bytes);

  @override
  Future<void> deleteBinary(String bucket, String name) =>
      inner.deleteBinary(bucket, name);

  @override
  Future<void> clearBucket(String bucket) => inner.clearBucket(bucket);
}
